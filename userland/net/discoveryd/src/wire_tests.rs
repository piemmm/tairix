//! Unit tests for the front ↔ decoder channel.

use super::{
    Budgets, Edge, FetchRequest, Form, FromDecoder, FromWsd, HostAddresses, Reported, ToDecoder,
    ToWsd, ASK_HEADER_LEN, CACHE_KEY_LEN, CONFIGURE_LEN, CONTROL_MAX, DATAGRAM_HEADER_LEN,
    DEADLINE_LEN, FETCHED_HEADER_LEN, FETCH_HEADER_LEN, GROUP_BURST, HOST_ADDRESSES_MAX,
    HOST_HEADER_LEN, HOST_NAMED_HEADER_LEN, LINK_LEN, MAX_FROM_DECODER, MAX_TO_DECODER,
    PUBLICATION_HEADER_LEN, REPLAYED_LEN, REPLAY_LEN, RNG_KEY_LEN, STOPPED_LEN, STOP_LEN, TICK_LEN,
    TRANSMIT_HEADER_LEN, WSD_BURST, WSD_DATAGRAM_HEADER_LEN, WSD_TRANSMIT_HEADER_LEN,
};
use crate::wsd_fixtures;
use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::discovery_ipc::{
    Answer, Change, Entry, ServiceTypeField, Transport, LABEL_MAX, SERVICE_NAME_MAX, TXT_MAX,
};
use tairix_abi::net::SOCKET_MAX_DATAGRAM;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_net::http::MAX_HOST_NAME;
use tairix_net::mdns::{Destination, MAX_MESSAGE_LEN, MAX_QUESTIONS};
use tairix_net::rate::BucketLevel;
use tairix_net::wsd::{MAX_ENDPOINT, MAX_METADATA, MAX_PATH};
use tairix_net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tairix_sandbox::wire::WireError;

fn iface(name: &[u8]) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out
}

fn encoded(frame: &ToDecoder<'_>) -> Vec<u8> {
    let mut out = vec![0u8; MAX_TO_DECODER];
    let len = frame.encode(&mut out).expect("fits");
    out.truncate(len);
    out
}

fn datagram(payload: &[u8]) -> Vec<u8> {
    encoded(&ToDecoder::Datagram {
        now: 42,
        interface: iface(b"eth0"),
        source: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)),
        port: 5353,
        to_group: true,
        payload,
    })
}

#[test]
fn every_front_frame_round_trips() {
    let cache_key = [0x11u8; CACHE_KEY_LEN];
    let rng_key = [0x22u8; RNG_KEY_LEN];
    let v6 = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7));
    for frame in [
        ToDecoder::Configure {
            cache_key: &cache_key,
            rng_key: &rng_key,
        },
        ToDecoder::Datagram {
            now: u64::MAX,
            interface: iface(b"wlan0"),
            source: v6,
            port: 41_234,
            to_group: true,
            payload: b"mdns bytes",
        },
        ToDecoder::Datagram {
            now: 0,
            interface: iface(b"eth0"),
            source: IpAddr::V4(Ipv4Addr::new(169, 254, 1, 2)),
            port: 5353,
            to_group: true,
            payload: &[],
        },
        ToDecoder::Tick { now: 7 },
        ToDecoder::Link {
            now: 8,
            interface: iface(b"eth1"),
            edge: Edge::Up(Budgets {
                group: BucketLevel {
                    scaled: u64::from(GROUP_BURST) * NANOS_PER_SEC_U64,
                    at: 7,
                },
                wsd: BucketLevel {
                    scaled: u64::from(WSD_BURST) * NANOS_PER_SEC_U64,
                    at: 6,
                },
            }),
        },
        ToDecoder::Link {
            now: 8,
            interface: iface(b"eth1"),
            edge: Edge::Up(EMPTY),
        },
        ToDecoder::Link {
            now: 9,
            interface: iface(b"eth1"),
            edge: Edge::Down,
        },
        ToDecoder::Ask {
            now: 10,
            question: u32::try_from(MAX_QUESTIONS - 1).unwrap(),
            form: Form::Instance,
            name: b"\x04_ipp\x04_tcp\x05local\x00",
        },
        ToDecoder::Stop { question: 3 },
        ToDecoder::Replay {
            question: 3,
            token: 4,
        },
    ] {
        let bytes = encoded(&frame);
        assert_eq!(ToDecoder::decode(&bytes), Ok(frame));
    }
    for (frame, len) in [
        (ToDecoder::Stop { question: 1 }, STOP_LEN),
        (
            ToDecoder::Replay {
                question: 1,
                token: 2,
            },
            REPLAY_LEN,
        ),
        (
            ToDecoder::Link {
                now: 0,
                interface: iface(b"eth0"),
                edge: Edge::Down,
            },
            LINK_LEN,
        ),
    ] {
        assert_eq!(encoded(&frame).len(), len);
    }
    assert_eq!(
        encoded(&ToDecoder::Configure {
            cache_key: &cache_key,
            rng_key: &rng_key
        })
        .len(),
        CONFIGURE_LEN
    );
    assert_eq!(encoded(&ToDecoder::Tick { now: 1 }).len(), TICK_LEN);
}

#[test]
fn the_largest_datagram_fits_and_a_larger_one_is_never_encoded() {
    let largest = vec![0xAB; SOCKET_MAX_DATAGRAM];
    assert_eq!(
        datagram(&largest).len(),
        DATAGRAM_HEADER_LEN + SOCKET_MAX_DATAGRAM
    );
    assert_eq!(
        MAX_TO_DECODER,
        (DATAGRAM_HEADER_LEN + SOCKET_MAX_DATAGRAM).max(FETCHED_HEADER_LEN + MAX_METADATA),
        "the longest frame is the larger of a datagram and a metadata response"
    );
    let larger = vec![0xAB; SOCKET_MAX_DATAGRAM + 1];
    let mut out = vec![0u8; MAX_TO_DECODER + 1];
    let frame = ToDecoder::Datagram {
        now: 0,
        interface: iface(b"eth0"),
        source: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        port: 5353,
        to_group: true,
        payload: &larger,
    };
    assert_eq!(frame.encode(&mut out), None);
    // A buffer too small for the frame is refused rather than overrun.
    assert_eq!(
        ToDecoder::Tick { now: 1 }.encode(&mut [0u8; TICK_LEN - 1]),
        None
    );
}

#[test]
fn a_malformed_front_frame_is_refused_whole() {
    let good = datagram(b"payload");
    // An unknown tag, and an empty frame.
    let mut unknown = good.clone();
    unknown[0] = 0x7F;
    assert_eq!(ToDecoder::decode(&unknown), Err(WireError::Malformed));
    assert_eq!(ToDecoder::decode(&[]), Err(WireError::Truncated));
    // A header cut short.
    assert_eq!(
        ToDecoder::decode(&good[..DATAGRAM_HEADER_LEN - 1]),
        Err(WireError::Truncated)
    );
    // An interface name the stack would never use.
    let mut name = good.clone();
    name[9] = b'E';
    assert_eq!(ToDecoder::decode(&name), Err(WireError::Malformed));
    // An unknown family, and an IPv4 address with a dirty tail.
    let mut family = good.clone();
    family[25] = 5;
    assert_eq!(ToDecoder::decode(&family), Err(WireError::Malformed));
    let mut tail = good.clone();
    tail[26 + 4] = 1;
    assert_eq!(ToDecoder::decode(&tail), Err(WireError::Malformed));
    // Trailing bytes after a fixed-length frame.
    let mut tick = encoded(&ToDecoder::Tick { now: 3 });
    tick.push(0);
    assert_eq!(ToDecoder::decode(&tick), Err(WireError::Malformed));
}

#[test]
fn a_datagram_frame_longer_than_any_delivery_is_refused() {
    let mut frame = datagram(&[]);
    frame.resize(DATAGRAM_HEADER_LEN + SOCKET_MAX_DATAGRAM + 1, 0);
    assert_eq!(ToDecoder::decode(&frame), Err(WireError::Malformed));
}

fn from_decoder(frame: &FromDecoder<'_>) -> Vec<u8> {
    let mut out = vec![0u8; MAX_FROM_DECODER];
    let len = frame.encode(&mut out).expect("fits");
    out.truncate(len);
    out
}

fn instance(label: &[u8]) -> Entry<'_> {
    Entry::Answer {
        request: 6,
        interface: iface(b"eth0"),
        change: Change::Added,
        ttl: 4500,
        answer: Answer::Instance { label },
    }
}

#[test]
fn every_decoder_frame_round_trips() {
    let largest = vec![0x5A; MAX_MESSAGE_LEN];
    for frame in [
        FromDecoder::Deadline(None),
        FromDecoder::Deadline(Some(u64::MAX)),
        FromDecoder::Answer(instance(b"Hall Printer")),
        FromDecoder::Held {
            token: 9,
            entry: instance(b"Lobby"),
        },
        FromDecoder::Replayed { token: 9 },
        FromDecoder::Linked {
            interface: iface(b"eth3"),
            up: false,
        },
        FromDecoder::Stopped { question: 0 },
        FromDecoder::Stopped {
            question: u32::try_from(MAX_QUESTIONS - 1).unwrap(),
        },
        FromDecoder::Transmit {
            interface: iface(b"eth0"),
            at: 11,
            to: Destination::Group,
            payload: b"query",
        },
        FromDecoder::Transmit {
            interface: iface(b"wlan0"),
            at: u64::MAX,
            to: Destination::Peer {
                addr: IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 9)),
                port: 49_152,
            },
            payload: &largest,
        },
    ] {
        assert_eq!(FromDecoder::decode(&from_decoder(&frame)), Ok(frame));
    }
    assert_eq!(
        from_decoder(&FromDecoder::Transmit {
            interface: iface(b"eth0"),
            at: 0,
            to: Destination::Group,
            payload: &largest,
        })
        .len(),
        MAX_FROM_DECODER
    );
    assert_eq!(
        from_decoder(&FromDecoder::Replayed { token: 1 }).len(),
        REPLAYED_LEN
    );
    assert_eq!(
        from_decoder(&FromDecoder::Stopped { question: 1 }).len(),
        STOPPED_LEN
    );
}

#[test]
fn no_frame_names_a_question_past_the_bound() {
    let past = u32::try_from(MAX_QUESTIONS).unwrap();
    let mut out = vec![0u8; MAX_TO_DECODER];
    for frame in [
        ToDecoder::Ask {
            now: 1,
            question: past,
            form: Form::AddressV4,
            name: b"\x04host\x05local\x00",
        },
        ToDecoder::Stop { question: past },
        ToDecoder::Replay {
            question: past,
            token: 1,
        },
    ] {
        assert_eq!(frame.encode(&mut out), None, "never built");
    }
    assert_eq!(
        FromDecoder::Stopped { question: past }.encode(&mut out),
        None
    );
    // Nor believed when built by hand.
    let mut stop = encoded(&ToDecoder::Stop { question: 0 });
    stop[1..].copy_from_slice(&past.to_le_bytes());
    assert_eq!(ToDecoder::decode(&stop), Err(WireError::Malformed));
    let mut stopped = from_decoder(&FromDecoder::Stopped { question: 0 });
    stopped[1..].copy_from_slice(&past.to_le_bytes());
    assert_eq!(FromDecoder::decode(&stopped), Err(WireError::Malformed));
}

#[test]
fn a_deadline_frame_is_believed_only_in_its_one_shape() {
    let good = from_decoder(&FromDecoder::Deadline(Some(9)));
    let mut tag = good.clone();
    tag[0] = 0x7F;
    assert_eq!(FromDecoder::decode(&tag), Err(WireError::Malformed));
    let mut flag = good.clone();
    flag[1] = 2;
    assert_eq!(FromDecoder::decode(&flag), Err(WireError::Malformed));
    // "No deadline" carries no instant.
    let mut absent = from_decoder(&FromDecoder::Deadline(None));
    absent[2] = 1;
    assert_eq!(FromDecoder::decode(&absent), Err(WireError::Malformed));
    assert_eq!(
        FromDecoder::decode(&good[..DEADLINE_LEN - 1]),
        Err(WireError::Truncated)
    );
    let mut long = good;
    long.push(0);
    assert_eq!(FromDecoder::decode(&long), Err(WireError::Malformed));
}

#[test]
fn an_answer_is_only_ever_an_answer_entry() {
    let flush = Entry::Flush {
        request: 1,
        interface: iface(b"eth0"),
    };
    let mut frame = vec![2u8];
    let mut entry = vec![0u8; flush.wire_len()];
    flush.encode(&mut entry).unwrap();
    frame.extend_from_slice(&entry);
    assert_eq!(FromDecoder::decode(&frame), Err(WireError::Malformed));
    let mut good = from_decoder(&FromDecoder::Answer(instance(b"x")));
    good.push(0);
    assert_eq!(
        FromDecoder::decode(&good),
        Err(WireError::Malformed),
        "bytes past the entry"
    );
}

#[test]
fn a_transmit_frame_names_one_shape_of_destination() {
    let group = from_decoder(&FromDecoder::Transmit {
        interface: iface(b"eth0"),
        at: 3,
        to: Destination::Group,
        payload: b"q",
    });
    let mut addressed = group.clone();
    addressed[27] = 1;
    assert_eq!(
        FromDecoder::decode(&addressed),
        Err(WireError::Malformed),
        "a group has no address"
    );
    let mut kind = group.clone();
    kind[25] = 2;
    assert_eq!(FromDecoder::decode(&kind), Err(WireError::Malformed));
    assert_eq!(
        FromDecoder::decode(&group[..TRANSMIT_HEADER_LEN]),
        Err(WireError::Malformed),
        "an empty datagram"
    );
    let mut long = group;
    long.resize(TRANSMIT_HEADER_LEN + MAX_MESSAGE_LEN + 1, 0);
    assert_eq!(FromDecoder::decode(&long), Err(WireError::Malformed));
}

#[test]
fn an_ask_names_a_form_and_a_name() {
    let good = encoded(&ToDecoder::Ask {
        now: 1,
        question: 2,
        form: Form::AddressV6,
        name: b"\x04host\x05local\x00",
    });
    let mut form = good.clone();
    form[13] = 9;
    assert_eq!(ToDecoder::decode(&form), Err(WireError::Malformed));
    let mut empty = good[..ASK_HEADER_LEN].to_vec();
    empty[14] = 0;
    assert_eq!(ToDecoder::decode(&empty), Err(WireError::Malformed));
    let mut short = good.clone();
    short.pop();
    assert_eq!(ToDecoder::decode(&short), Err(WireError::Truncated));
    let mut link = encoded(&ToDecoder::Link {
        now: 0,
        interface: iface(b"eth0"),
        edge: Edge::Down,
    });
    link[25] = 2;
    assert_eq!(ToDecoder::decode(&link), Err(WireError::Malformed));
}

const EMPTY: Budgets = Budgets {
    group: BucketLevel { scaled: 0, at: 0 },
    wsd: BucketLevel { scaled: 0, at: 0 },
};

/// A link going down carries no budget, and one coming up no more than each
/// budget holds: anything else is no frame the front sends.
#[test]
fn a_link_edge_carries_a_budget_only_coming_up_and_only_one_a_group_holds() {
    let down = encoded(&ToDecoder::Link {
        now: 0,
        interface: iface(b"eth0"),
        edge: Edge::Down,
    });
    for at in 26..LINK_LEN {
        let mut dirty = down.clone();
        dirty[at] = 1;
        assert_eq!(ToDecoder::decode(&dirty), Err(WireError::Malformed));
    }
    let over_group = BucketLevel {
        scaled: u64::from(GROUP_BURST) * NANOS_PER_SEC_U64 + 1,
        at: 0,
    };
    let over_wsd = BucketLevel {
        scaled: u64::from(WSD_BURST) * NANOS_PER_SEC_U64 + 1,
        at: 0,
    };
    for (budgets, field) in [
        (
            Budgets {
                group: over_group,
                ..EMPTY
            },
            26..34,
        ),
        (
            Budgets {
                wsd: over_wsd,
                ..EMPTY
            },
            42..50,
        ),
    ] {
        let edge = ToDecoder::Link {
            now: 0,
            interface: iface(b"eth0"),
            edge: Edge::Up(budgets),
        };
        assert_eq!(edge.encode(&mut [0u8; LINK_LEN]), None, "never encoded");
        let mut forged = down.clone();
        forged[25] = 1;
        let scaled = budgets.group.scaled.max(budgets.wsd.scaled);
        forged[field].copy_from_slice(&scaled.to_le_bytes());
        assert_eq!(ToDecoder::decode(&forged), Err(WireError::Malformed));
    }
}

const NINE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));

fn fetch_request<'a>(path: &'a str, endpoint: &'a str) -> FetchRequest<'a> {
    FetchRequest {
        interface: iface(b"eth0"),
        fetch: 5,
        addr: NINE,
        port: 5357,
        path,
        endpoint,
        name: None,
    }
}

#[test]
fn every_ws_discovery_frame_round_trips_at_its_bounds() {
    let largest = vec![0x3C; SOCKET_MAX_DATAGRAM];
    let metadata = vec![b'm'; MAX_METADATA];
    let v6 = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7));
    for (frame, len) in [
        (
            ToWsd::Datagram {
                now: 1,
                interface: iface(b"eth0"),
                source: NINE,
                payload: b"<soap:Envelope/>",
            },
            WSD_DATAGRAM_HEADER_LEN + 16,
        ),
        (
            ToWsd::Datagram {
                now: u64::MAX,
                interface: iface(b"wlan0"),
                source: v6,
                payload: &largest,
            },
            WSD_DATAGRAM_HEADER_LEN + SOCKET_MAX_DATAGRAM,
        ),
        (
            ToWsd::Fetched {
                now: 2,
                interface: iface(b"eth0"),
                fetch: u32::MAX,
                response: &metadata,
            },
            FETCHED_HEADER_LEN + MAX_METADATA,
        ),
        (
            ToWsd::FetchFailed {
                now: 3,
                interface: iface(b"eth0"),
                fetch: 0,
            },
            FETCHED_HEADER_LEN,
        ),
    ] {
        let bytes = encoded(&ToDecoder::Wsd(frame));
        assert_eq!(bytes.len(), len);
        assert!(bytes.len() <= MAX_TO_DECODER);
        assert_eq!(ToDecoder::decode(&bytes), Ok(ToDecoder::Wsd(frame)));
    }
    let long_path = alloc::format!("/{}", "p".repeat(MAX_PATH - 1));
    let long_endpoint = "e".repeat(MAX_ENDPOINT);
    let long_name = wsd_fixtures::longest_host_name();
    for (frame, len) in [
        (
            FromWsd::Transmit {
                interface: iface(b"eth0"),
                at: 9,
                payload: b"probe",
            },
            WSD_TRANSMIT_HEADER_LEN + 5,
        ),
        (
            FromWsd::Fetch(fetch_request("/meta", "urn:uuid:0001")),
            FETCH_HEADER_LEN + 5 + 13,
        ),
        (
            FromWsd::Fetch(FetchRequest {
                name: Some("OFFICE"),
                ..fetch_request("/meta", "urn:uuid:0001")
            }),
            FETCH_HEADER_LEN + 5 + 13 + 6,
        ),
        (
            FromWsd::Fetch(FetchRequest {
                addr: v6,
                name: Some(&long_name),
                ..fetch_request(&long_path, &long_endpoint)
            }),
            FETCH_HEADER_LEN + MAX_PATH + MAX_ENDPOINT + MAX_HOST_NAME,
        ),
    ] {
        let bytes = from_decoder(&FromDecoder::Wsd(frame));
        assert_eq!(bytes.len(), len);
        assert_eq!(FromDecoder::decode(&bytes), Ok(FromDecoder::Wsd(frame)));
    }
}

#[test]
fn a_ws_discovery_frame_past_its_bounds_is_never_built_nor_believed() {
    let mut out = vec![0u8; MAX_TO_DECODER + 1];
    let too_much = vec![0u8; MAX_METADATA + 1];
    let overfull = ToWsd::Fetched {
        now: 1,
        interface: iface(b"eth0"),
        fetch: 1,
        response: &too_much,
    };
    assert_eq!(ToDecoder::Wsd(overfull).encode(&mut out), None);
    let mut failed = encoded(&ToDecoder::Wsd(ToWsd::FetchFailed {
        now: 1,
        interface: iface(b"eth0"),
        fetch: 1,
    }));
    failed.push(0);
    assert_eq!(
        ToDecoder::decode(&failed),
        Err(WireError::Malformed),
        "a failure carries nothing"
    );
    let mut fetched = encoded(&ToDecoder::Wsd(ToWsd::Fetched {
        now: 1,
        interface: iface(b"eth0"),
        fetch: 1,
        response: &[],
    }));
    fetched.resize(FETCHED_HEADER_LEN + MAX_METADATA + 1, b'm');
    assert_eq!(ToDecoder::decode(&fetched), Err(WireError::Malformed));
    let empty = from_decoder(&FromDecoder::Wsd(FromWsd::Transmit {
        interface: iface(b"eth0"),
        at: 1,
        payload: b"x",
    }));
    assert_eq!(
        FromDecoder::decode(&empty[..WSD_TRANSMIT_HEADER_LEN]),
        Err(WireError::Malformed),
        "an empty datagram"
    );
}

#[test]
fn a_fetch_outside_its_grammar_is_never_built_nor_believed() {
    let mut out = vec![0u8; MAX_FROM_DECODER];
    for bad in [
        fetch_request("relative", "urn:uuid:0001"),
        fetch_request("/a b", "urn:uuid:0001"),
        fetch_request("/meta", "urn:a&b"),
        fetch_request("/meta", ""),
        FetchRequest {
            port: 0,
            ..fetch_request("/meta", "urn:uuid:0001")
        },
        FetchRequest {
            name: Some(""),
            ..fetch_request("/meta", "urn:uuid:0001")
        },
        FetchRequest {
            name: Some("OFFICE\r\nX: y"),
            ..fetch_request("/meta", "urn:uuid:0001")
        },
        FetchRequest {
            name: Some("192.168.001.9"),
            ..fetch_request("/meta", "urn:uuid:0001")
        },
    ] {
        assert_eq!(
            FromDecoder::Wsd(FromWsd::Fetch(bad)).encode(&mut out),
            None,
            "{bad:?}"
        );
    }
    let named = from_decoder(&FromDecoder::Wsd(FromWsd::Fetch(FetchRequest {
        name: Some("OFFICE"),
        ..fetch_request("/meta", "urn:uuid:0001")
    })));
    let mut split = named.clone();
    let colon_at = named.len() - 3;
    split[colon_at] = b':';
    assert_eq!(
        FromDecoder::decode(&split),
        Err(WireError::Malformed),
        "a name that could carry a port into the Host field"
    );
    let good = from_decoder(&FromDecoder::Wsd(FromWsd::Fetch(fetch_request(
        "/meta",
        "urn:uuid:0001",
    ))));
    let mut space = good.clone();
    space[FETCH_HEADER_LEN + 2] = b' ';
    assert_eq!(
        FromDecoder::decode(&space),
        Err(WireError::Malformed),
        "a path that ends the line"
    );
    let mut port = good.clone();
    port[38..40].fill(0);
    assert_eq!(FromDecoder::decode(&port), Err(WireError::Malformed));
    let mut long = good.clone();
    long[40] += 1;
    assert_eq!(
        FromDecoder::decode(&long),
        Err(WireError::Truncated),
        "lengths past the frame"
    );
    let mut short = good.clone();
    short[40] -= 1;
    assert_eq!(
        FromDecoder::decode(&short),
        Err(WireError::Malformed),
        "lengths short of it"
    );
    let mut trailing = good;
    trailing.push(b'x');
    assert_eq!(FromDecoder::decode(&trailing), Err(WireError::Malformed));
}

fn host_addresses(count: usize) -> HostAddresses {
    let mut addresses = HostAddresses::default();
    for last in 0..u8::try_from(count).unwrap() {
        assert!(addresses.push(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))));
    }
    addresses
}

#[test]
fn every_announcement_frame_round_trips_at_its_bounds() {
    let label = [b'a'; LABEL_MAX];
    let service = [b's'; SERVICE_NAME_MAX];
    let txt = [b't'; TXT_MAX];
    let mut addresses = host_addresses(HOST_ADDRESSES_MAX - 1);
    assert!(addresses.push(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1))));
    for frame in [
        ToDecoder::Host {
            now: u64::MAX,
            interface: iface(b"eth0"),
            claim: u64::MAX,
            label: &label,
            addresses,
        },
        ToDecoder::Host {
            now: 0,
            interface: iface(b"eth0"),
            claim: 1,
            label: b"",
            addresses: HostAddresses::default(),
        },
        ToDecoder::Publish {
            now: 1,
            interface: iface(b"eth0"),
            publication: u32::MAX,
            claim: u64::MAX,
            port: u16::MAX,
            service: ServiceTypeField {
                name: &service,
                transport: Transport::Udp,
            },
            instance: &label,
            txt: &txt,
        },
        ToDecoder::Withdraw {
            now: 2,
            interface: iface(b"wlan0"),
            publication: 7,
        },
        ToDecoder::Retire { now: 3 },
    ] {
        let bytes = encoded(&frame);
        assert!(
            bytes.len() <= CONTROL_MAX,
            "the front's control buffer holds it"
        );
        assert_eq!(ToDecoder::decode(&bytes), Ok(frame));
    }
    for frame in [
        FromDecoder::Publication {
            interface: iface(b"eth0"),
            publication: u32::MAX,
            claim: u64::MAX,
            reported: Reported::Live { label: &label },
        },
        FromDecoder::Publication {
            interface: iface(b"eth0"),
            publication: 0,
            claim: 1,
            reported: Reported::Conflicted,
        },
        FromDecoder::HostConflicted {
            interface: iface(b"bond1"),
            claim: u64::MAX,
        },
        FromDecoder::HostNamed {
            interface: iface(b"bond1"),
            claim: 7,
            label: &label,
        },
        FromDecoder::Retired,
    ] {
        assert_eq!(FromDecoder::decode(&from_decoder(&frame)), Ok(frame));
    }
}

#[test]
fn an_announcement_frame_out_of_shape_is_never_built() {
    let mut out = vec![0u8; MAX_TO_DECODER];
    let ipp = ServiceTypeField {
        name: b"ipp",
        transport: Transport::Tcp,
    };
    let refused = [
        ToDecoder::Host {
            now: 0,
            interface: iface(b"eth0"),
            claim: 1,
            label: b"desk",
            addresses: HostAddresses::default(),
        },
        ToDecoder::Host {
            now: 0,
            interface: iface(b"eth0"),
            claim: 1,
            label: b"",
            addresses: host_addresses(1),
        },
        ToDecoder::Host {
            now: 0,
            interface: iface(b"eth0"),
            claim: 1,
            label: &[b'a'; LABEL_MAX + 1],
            addresses: host_addresses(1),
        },
        ToDecoder::Publish {
            now: 0,
            interface: iface(b"eth0"),
            publication: 1,
            claim: 1,
            port: 0,
            service: ipp,
            instance: b"Hall",
            txt: b"",
        },
        ToDecoder::Publish {
            now: 0,
            interface: iface(b"eth0"),
            publication: 1,
            claim: 1,
            port: 631,
            service: ServiceTypeField {
                name: b"",
                transport: Transport::Tcp,
            },
            instance: b"Hall",
            txt: b"",
        },
        ToDecoder::Publish {
            now: 0,
            interface: iface(b"eth0"),
            publication: 1,
            claim: 1,
            port: 631,
            service: ipp,
            instance: b"",
            txt: b"",
        },
        ToDecoder::Publish {
            now: 0,
            interface: iface(b"eth0"),
            publication: 1,
            claim: 1,
            port: 631,
            service: ipp,
            instance: b"Hall",
            txt: &[0; TXT_MAX + 1],
        },
    ];
    for frame in refused {
        assert_eq!(frame.encode(&mut out), None, "{frame:?}");
    }
    let mut out = vec![0u8; MAX_FROM_DECODER];
    let long = [b'a'; LABEL_MAX + 1];
    for label in [&b""[..], &long] {
        let frame = FromDecoder::Publication {
            interface: iface(b"eth0"),
            publication: 1,
            claim: 1,
            reported: Reported::Live { label },
        };
        assert_eq!(frame.encode(&mut out), None, "{label:?}");
        let named = FromDecoder::HostNamed {
            interface: iface(b"eth0"),
            claim: 1,
            label,
        };
        assert_eq!(named.encode(&mut out), None, "{label:?}");
    }
}

#[test]
fn a_host_frame_out_of_shape_is_never_believed() {
    let host = encoded(&ToDecoder::Host {
        now: 0,
        interface: iface(b"eth0"),
        claim: 1,
        label: b"desk",
        addresses: host_addresses(2),
    });
    let patched = |at: usize, byte: u8| {
        let mut frame = host.clone();
        frame[at] = byte;
        ToDecoder::decode(&frame).map(|_| ())
    };
    let label = HOST_HEADER_LEN - 2;
    assert_eq!(
        patched(label, 0),
        Err(WireError::Malformed),
        "addresses, no label"
    );
    assert_eq!(
        patched(label + 1, 0),
        Err(WireError::Malformed),
        "a label, no address"
    );
    let past = u8::try_from(HOST_ADDRESSES_MAX + 1).unwrap();
    assert_eq!(patched(label + 1, past), Err(WireError::Malformed));
    assert_eq!(
        patched(label, u8::try_from(LABEL_MAX + 1).unwrap()),
        Err(WireError::Malformed)
    );
    let first = HOST_HEADER_LEN + b"desk".len();
    assert_eq!(
        patched(first, 9),
        Err(WireError::Malformed),
        "an unknown family"
    );
    assert_eq!(
        patched(first + 5, 1),
        Err(WireError::Malformed),
        "a dirty IPv4 tail"
    );
    let mut twice = host.clone();
    twice.copy_within(first..first + 17, first + 17);
    assert_eq!(
        ToDecoder::decode(&twice),
        Err(WireError::Malformed),
        "one address twice"
    );
    let mut trailing = host.clone();
    trailing.push(0);
    assert_eq!(ToDecoder::decode(&trailing), Err(WireError::Malformed));
}

#[test]
fn a_publish_frame_out_of_shape_is_never_believed() {
    let publish = encoded(&ToDecoder::Publish {
        now: 0,
        interface: iface(b"eth0"),
        publication: 1,
        claim: 1,
        port: 631,
        service: ServiceTypeField {
            name: b"ipp",
            transport: Transport::Tcp,
        },
        instance: b"Hall",
        txt: b"",
    });
    let patched = |at: usize, byte: u8| {
        let mut frame = publish.clone();
        frame[at] = byte;
        ToDecoder::decode(&frame).map(|_| ())
    };
    let port = 1 + 8 + IF_NAME_LEN + 4 + 8;
    for (at, byte, why) in [
        (port, 0, "port zero"),
        (port + 2, 0xFF, "an unknown transport"),
        (port + 3, 0, "no service name"),
        (port + 4, 0, "no instance label"),
        (port + 6, 0xFF, "a TXT past its bound"),
    ] {
        let mut frame = publish.clone();
        frame[at] = byte;
        if at == port {
            frame[at + 1] = 0;
        }
        assert_eq!(
            ToDecoder::decode(&frame),
            Err(WireError::Malformed),
            "{why}"
        );
    }
    assert_eq!(
        patched(0, 0x7F),
        Err(WireError::Malformed),
        "an unknown tag"
    );
    assert_eq!(
        ToDecoder::decode(&publish[..publish.len() - 1]),
        Err(WireError::Truncated)
    );
}

#[test]
fn a_report_on_a_publication_out_of_shape_is_never_believed() {
    let live = from_decoder(&FromDecoder::Publication {
        interface: iface(b"eth0"),
        publication: 1,
        claim: 1,
        reported: Reported::Live { label: b"Hall" },
    });
    let kind = PUBLICATION_HEADER_LEN - 2;
    let mut conflicted_with_label = live.clone();
    conflicted_with_label[kind] = 2;
    assert_eq!(
        FromDecoder::decode(&conflicted_with_label),
        Err(WireError::Malformed)
    );
    for standing in [0, 3, 0xFF] {
        let mut frame = live.clone();
        frame[kind] = standing;
        assert_eq!(
            FromDecoder::decode(&frame),
            Err(WireError::Malformed),
            "no lapse"
        );
    }
    let empty_live = [&live[..kind], &[1, 0][..]].concat();
    assert_eq!(FromDecoder::decode(&empty_live), Err(WireError::Malformed));
    let mut retired = from_decoder(&FromDecoder::Retired);
    retired.push(0);
    assert_eq!(FromDecoder::decode(&retired), Err(WireError::Malformed));
    let mut unnamed = from_decoder(&FromDecoder::HostConflicted {
        interface: iface(b"eth0"),
        claim: 1,
    });
    unnamed[1] = b'E';
    assert_eq!(FromDecoder::decode(&unnamed), Err(WireError::Malformed));
    let named = from_decoder(&FromDecoder::HostNamed {
        interface: iface(b"eth0"),
        claim: 1,
        label: b"desk",
    });
    let length = HOST_NAMED_HEADER_LEN - 1;
    for (byte, why) in [(0, "no label"), (5, "a label past the frame")] {
        let mut frame = named.clone();
        frame[length] = byte;
        assert!(FromDecoder::decode(&frame).is_err(), "{why}");
    }
    let mut long = named.clone();
    long[length] = u8::try_from(LABEL_MAX + 1).unwrap();
    long.resize(HOST_NAMED_HEADER_LEN + LABEL_MAX + 1, b'a');
    assert_eq!(FromDecoder::decode(&long), Err(WireError::Malformed));
}
