//! Unit tests for the publication table and what a link may announce.

use super::*;
use alloc::vec::Vec;
use tairix_abi::discovery_ipc::Transport;
use tairix_abi::net_ipc::{NetIfAddr, NetIfKind, NET_IF_MAX_ADDRS};
use tairix_net::{IpAddr, Ipv4Addr, Ipv6Addr};

const ETH0: [u8; IF_NAME_LEN] = *b"eth0\0\0\0\0\0\0\0\0\0\0\0\0";
const ETH1: [u8; IF_NAME_LEN] = *b"eth1\0\0\0\0\0\0\0\0\0\0\0\0";
const WLAN0: [u8; IF_NAME_LEN] = *b"wlan0\0\0\0\0\0\0\0\0\0\0\0";

fn label(bytes: &[u8]) -> Option<Vec<u8>> {
    HostLabel::of(bytes).map(|label| label.as_bytes().to_vec())
}

/// What the decoder was told of a publication on `link`, under host frame 1.
fn on(link: [u8; IF_NAME_LEN], standing: Announcement) -> OnLink {
    on_under(link, standing, 1)
}

fn on_under(link: [u8; IF_NAME_LEN], standing: Announcement, host: u64) -> OnLink {
    OnLink {
        link,
        standing,
        claim: 10 + host,
        host,
        label: ArrayVec::new(),
    }
}

fn standing(publication: &Publication, link: &[u8; IF_NAME_LEN]) -> Option<Announcement> {
    publication.on(link).map(|on| on.standing)
}

#[test]
fn a_host_label_is_the_first_label_of_a_host_name_that_has_one() {
    assert_eq!(label(b"desk"), Some(b"desk".to_vec()));
    assert_eq!(label(b"desk.example.org"), Some(b"desk".to_vec()));
    assert_eq!(label(b"Desk-2"), Some(b"Desk-2".to_vec()));
    let longest = [b'a'; LABEL_MAX];
    assert_eq!(label(&longest), Some(longest.to_vec()));
    for refused in [
        &b""[..],
        b".desk",
        b"-desk",
        b"desk-",
        b"de_sk",
        b"de sk",
        &[b'a'; LABEL_MAX + 1],
    ] {
        assert_eq!(label(refused), None, "{refused:?}");
    }
}

fn address(
    family: NetAddrFamily,
    addr: [u8; 16],
    state: NetAddrState,
    temporary: bool,
) -> NetIfAddr {
    NetIfAddr {
        family,
        prefix: 64,
        state,
        addr,
        temporary,
    }
}

fn v4(last: u8) -> [u8; 16] {
    let mut addr = [0; 16];
    addr[..4].copy_from_slice(&[192, 168, 1, last]);
    addr
}

fn v6(last: u8) -> [u8; 16] {
    let mut addr = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    addr[15] = last;
    addr
}

fn record(addrs: &[NetIfAddr]) -> NetInterfaceStateRecord {
    let mut slots = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    slots[..addrs.len()].copy_from_slice(addrs);
    NetInterfaceStateRecord {
        name: ETH0,
        kind: NetIfKind::Ethernet,
        link_up: true,
        addr_count: u8::try_from(addrs.len()).unwrap(),
        addrs: slots,
        discovery: DiscoveryPosture::Publish,
    }
}

#[test]
fn an_announcement_carries_usable_ipv4_and_temporary_ipv6_addresses_alone() {
    use NetAddrFamily::{V4, V6};
    use NetAddrState::{Deprecated, Preferred, Tentative};
    let view = InterfaceView::of(&record(&[
        address(V4, v4(10), Preferred, false),
        address(V4, v4(11), Tentative, false),
        address(V6, v6(1), Preferred, false),
        address(V6, v6(2), Preferred, true),
        address(V6, v6(3), Deprecated, true),
    ]));
    let advertised = [
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        IpAddr::V6(Ipv6Addr::from(v6(2))),
    ];
    assert_eq!(
        view.advertised.as_slice(),
        advertised,
        "never a stable IPv6 address, nor one not yet or no longer usable"
    );
    assert_eq!(
        view.held.as_slice().len(),
        5,
        "a socket bound to any is reached there"
    );
    assert_eq!(view.posture, DiscoveryPosture::Publish);
    assert_eq!(view.name, ETH0);
}

#[test]
fn an_interface_view_reads_no_slot_past_the_count() {
    let mut full = record(&[address(
        NetAddrFamily::V4,
        v4(1),
        NetAddrState::Preferred,
        false,
    )]);
    full.addr_count = u8::MAX;
    full.addrs =
        [address(NetAddrFamily::V4, v4(9), NetAddrState::Preferred, false); NET_IF_MAX_ADDRS];
    let view = InterfaceView::of(&full);
    assert_eq!(
        view.held.as_slice(),
        [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9))]
    );
}

fn serving(addr: [u8; 16]) -> Serving {
    Serving {
        watch: 1,
        local: SocketAddr {
            family: NetAddrFamily::V4,
            addr,
            port: 631,
        },
    }
}

#[test]
fn a_socket_is_reached_where_it_is_bound() {
    let mut held = HostAddresses::default();
    held.push(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(serving([0; 16]).reached_from(&held), "bound to no address");
    assert!(serving(v4(10)).reached_from(&held));
    assert!(!serving(v4(11)).reached_from(&held), "bound elsewhere");
}

#[test]
fn a_host_record_names_the_families_it_carries() {
    let told = |list: &[IpAddr]| {
        let mut addresses = HostAddresses::default();
        for &address in list {
            addresses.push(address);
        }
        HostTold {
            label: HostLabel::of(b"desk").unwrap(),
            addresses,
        }
        .families()
    };
    let four = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
    let six = IpAddr::V6(Ipv6Addr::from(v6(2)));
    assert_eq!(told(&[four]), (true, false));
    assert_eq!(told(&[six]), (false, true));
    assert_eq!(told(&[four, six]), (true, true));
    assert_eq!(told(&[]), (false, false));
}

#[test]
fn a_claim_is_believed_only_as_the_engine_renames_it() {
    use NameKind::{Host, Instance};
    assert!(admits_rename(b"desk", b"desk", Host));
    assert!(admits_rename(b"desk", b"desk-2", Host));
    let last = alloc::format!("desk-{}", u32::from(MAX_RENAMES) + 1);
    assert!(admits_rename(b"desk", last.as_bytes(), Host), "{last}");
    let past = alloc::format!("desk-{}", u32::from(MAX_RENAMES) + 2);
    assert!(!admits_rename(b"desk", past.as_bytes(), Host), "{past}");
    for stranger in [&b"study"[..], b"desk (2)", b"desk-0", b"desk-1", b"Desk"] {
        assert!(!admits_rename(b"desk", stranger, Host), "{stranger:?}");
    }
    assert!(admits_rename(b"Hall", b"Hall (2)", Instance));
    assert!(!admits_rename(b"Hall", b"Hall-2", Instance));
    assert!(!admits_rename(b"Hall", b"Annex", Instance));
}

fn admitted(account: u32, request: u32) -> Admitted {
    Admitted {
        session: 1,
        request,
        owner: ProcId::from_raw([3; 16]),
        account,
        service: ServiceType::new(b"ipp", Transport::Tcp).unwrap(),
        instance: InstanceName::new(b"Hall").unwrap(),
        port: 631,
        txt: TxtRecord::new(b"").unwrap(),
        serving: {
            let mut one = ArrayVec::new();
            assert!(one.try_push(serving([0; 16])).is_ok());
            one
        },
    }
}

#[test]
fn the_service_and_each_account_hold_a_bounded_number() {
    let mut publications = Publications::default();
    let mut request = 0;
    for _ in 0..PUBLICATIONS_PER_ACCOUNT {
        request += 1;
        publications.admit(admitted(1, request)).unwrap();
    }
    assert!(publications.full_for(1));
    assert!(
        !publications.full_for(2),
        "one account cannot take every slot"
    );
    assert_eq!(
        publications.admit(admitted(1, 99)).err(),
        Some(Errno::LimitExceeded)
    );
    let mut account = 2;
    while publications.len() < PUBLICATIONS_MAX {
        request += 1;
        if publications.full_for(account) {
            account += 1;
        }
        publications.admit(admitted(account, request)).unwrap();
    }
    assert!(
        publications.full_for(account + 1),
        "nor every account all of them"
    );
    assert_eq!(
        publications.admit(admitted(account + 1, 99)).err(),
        Some(Errno::LimitExceeded)
    );
}

#[test]
fn a_wire_id_is_never_reused() {
    let mut publications = Publications::default();
    let first = publications.admit(admitted(1, 1)).unwrap();
    publications.end(0);
    assert!(publications.is_empty(), "never announced, so owed nothing");
    let second = publications.admit(admitted(1, 2)).unwrap();
    assert_ne!(first, second);
    assert!(publications.issued(first) && publications.issued(second));
    assert!(!publications.issued(second + 1));
    assert_eq!(
        publications.by_wire(first),
        None,
        "an ended one is not found"
    );
    assert_eq!(publications.by_wire(second), Some(0));
}

#[test]
fn an_ended_publication_answers_nothing_and_owes_each_link_its_withdrawal() {
    let mut publications = Publications::default();
    let wire = publications.admit(admitted(1, 1)).unwrap();
    let publication = publications.get_mut(0).unwrap();
    publication.set(on(ETH0, Announcement::Live)).unwrap();
    publication.set(on(WLAN0, Announcement::Asked)).unwrap();
    publication.set(on(ETH1, Announcement::Conflicted)).unwrap();

    publications.end(0);
    assert!(publications.get(0).is_none());
    assert_eq!(publications.find(1, 1), None);
    assert_eq!(publications.by_watch(1), None);
    assert_eq!(publications.first_live(), None);

    let mut owed = Vec::new();
    while let Some(withdrawal) = publications.next_owed() {
        owed.push(withdrawal);
        publications.owed_sent();
        assert!(owed.len() <= 3, "the owed withdrawals end");
    }
    owed.sort_unstable();
    assert_eq!(
        owed,
        [(ETH0, wire), (WLAN0, wire)],
        "none where the decoder already gave it up"
    );
    assert!(publications.is_empty(), "dropped once owed nothing");
}

#[test]
fn an_ended_publication_counts_against_its_account_until_withdrawn() {
    let mut publications = Publications::default();
    for request in 1..=u32::try_from(PUBLICATIONS_PER_ACCOUNT).unwrap() {
        publications.admit(admitted(1, request)).unwrap();
    }
    publications
        .get_mut(0)
        .unwrap()
        .set(on(ETH0, Announcement::Live))
        .unwrap();
    publications.end(0);
    assert!(
        publications.full_for(1),
        "its records stand until withdrawn"
    );
    publications.owed_sent();
    assert!(!publications.full_for(1));
}

#[test]
fn a_link_lost_reports_live_standings_and_settles_what_ended_ones_owed() {
    let mut publications = Publications::default();
    publications.admit(admitted(1, 1)).unwrap();
    publications.admit(admitted(1, 2)).unwrap();
    publications
        .get_mut(0)
        .unwrap()
        .set(on(ETH0, Announcement::Live))
        .unwrap();
    let ended = publications.get_mut(1).unwrap();
    ended.set(on(ETH0, Announcement::Asked)).unwrap();
    publications.end(1);
    assert!(publications.next_owed().is_some());

    let mut reported = Vec::new();
    publications.forget_link(&ETH0, &mut |publication, was| {
        reported.push((publication.request, was));
    });
    assert_eq!(reported, [(1, Announcement::Live)]);
    assert_eq!(publications.len(), 1, "the ended one owed nothing more");
    assert_eq!(publications.next_owed(), None);
    assert_eq!(publications.get(0).unwrap().on(&ETH0), None);
}

#[test]
fn a_host_record_given_up_takes_what_was_asked_for_under_it_and_before() {
    let mut publications = Publications::default();
    for request in 1..=3 {
        publications.admit(admitted(1, request)).unwrap();
    }
    for (index, host) in [(0, 3), (1, 5), (2, 8)] {
        let publication = publications.get_mut(index).unwrap();
        publication
            .set(on_under(ETH0, Announcement::Live, host))
            .unwrap();
        publication
            .set(on_under(WLAN0, Announcement::Live, host))
            .unwrap();
    }
    publications.end(1);

    let mut reported = Vec::new();
    publications.forget_host(&ETH0, 5, &mut |publication, was| {
        reported.push((publication.request, was));
    });
    assert_eq!(
        reported,
        [(1, Announcement::Live)],
        "the live one under an earlier frame; the ended one is owed nothing"
    );
    assert_eq!(standing(publications.get(0).unwrap(), &ETH0), None);
    assert_eq!(
        standing(publications.get(2).unwrap(), &ETH0),
        Some(Announcement::Live),
        "asked for under a later frame, it stands"
    );
    assert_eq!(
        standing(publications.get(0).unwrap(), &WLAN0),
        Some(Announcement::Live),
        "another link's record is its own"
    );
    assert_eq!(publications.next_owed().map(|(link, _)| link), Some(WLAN0));
}

fn watched(watch: SocketId, family: NetAddrFamily) -> Serving {
    Serving {
        watch,
        local: SocketAddr {
            family,
            addr: [0; 16],
            port: 445,
        },
    }
}

#[test]
fn a_watch_is_shared_by_its_owners_publications_and_ends_with_the_last() {
    let owner = ProcId::from_raw([3; 16]);
    let other = ProcId::from_raw([4; 16]);
    let stream = SocketType::Stream;
    let mut publications = Publications::default();
    assert_eq!(
        publications.share_watch(owner, NetAddrFamily::V4, 445, stream),
        None
    );
    publications
        .add_watch(owner, stream, watched(7, NetAddrFamily::V4))
        .unwrap();
    assert_eq!(
        publications.share_watch(owner, NetAddrFamily::V4, 445, stream),
        Some(watched(7, NetAddrFamily::V4))
    );
    for (who, family, port, kind) in [
        (other, NetAddrFamily::V4, 445, stream),
        (owner, NetAddrFamily::V6, 445, stream),
        (owner, NetAddrFamily::V4, 446, stream),
        (owner, NetAddrFamily::V4, 445, SocketType::Datagram),
    ] {
        assert_eq!(publications.share_watch(who, family, port, kind), None);
    }
    assert!(!publications.release_watch(7), "one user left");
    assert!(publications.release_watch(7), "the last gone");
    assert!(!publications.release_watch(7), "and forgotten");
    publications
        .add_watch(owner, stream, watched(8, NetAddrFamily::V4))
        .unwrap();
    assert!(publications.forget_watch(8));
    assert!(!publications.forget_watch(8));
    assert_eq!(
        publications.share_watch(owner, NetAddrFamily::V4, 445, stream),
        None
    );
}

#[test]
fn ending_a_publication_ends_only_the_watches_no_other_uses() {
    let owner = ProcId::from_raw([3; 16]);
    let stream = SocketType::Stream;
    let mut publications = Publications::default();
    let both = |watch: SocketId| {
        let mut serving = ArrayVec::new();
        assert!(serving.try_push(watched(watch, NetAddrFamily::V4)).is_ok());
        serving
    };
    publications
        .add_watch(owner, stream, watched(7, NetAddrFamily::V4))
        .unwrap();
    publications
        .admit(Admitted {
            serving: both(7),
            ..admitted(1, 1)
        })
        .unwrap();
    assert!(publications
        .share_watch(owner, NetAddrFamily::V4, 445, stream)
        .is_some());
    publications
        .admit(Admitted {
            serving: both(7),
            ..admitted(1, 2)
        })
        .unwrap();
    assert!(publications.end(0).is_empty(), "the other still uses it");
    assert_eq!(
        publications.by_watch(7),
        Some(0),
        "the ended one, owed nothing, is gone"
    );
    assert_eq!(publications.end(0).as_slice(), [7]);
}

#[test]
fn a_decoder_gone_drops_ended_publications_and_every_standing() {
    let mut publications = Publications::default();
    publications.admit(admitted(1, 1)).unwrap();
    publications.admit(admitted(1, 2)).unwrap();
    let live = publications.get_mut(0).unwrap();
    live.set(on(ETH0, Announcement::Live)).unwrap();
    live.set(on(WLAN0, Announcement::Asked)).unwrap();
    publications
        .get_mut(1)
        .unwrap()
        .set(on(ETH0, Announcement::Live))
        .unwrap();
    publications.end(1);

    let mut reported = Vec::new();
    publications.forget_decoder(&mut |publication, link, was| {
        reported.push((publication.request, link, was));
    });
    reported.sort_unstable_by_key(|&(_, link, _)| link);
    assert_eq!(
        reported,
        [
            (1, ETH0, Announcement::Live),
            (1, WLAN0, Announcement::Asked)
        ]
    );
    assert_eq!(publications.len(), 1);
    assert_eq!(publications.next_owed(), None);
    let publication = publications.get(0).unwrap();
    assert_eq!(
        (standing(publication, &ETH0), standing(publication, &WLAN0)),
        (None, None)
    );
}

#[test]
fn a_standing_is_recorded_changed_and_forgotten() {
    let mut publications = Publications::default();
    publications.admit(admitted(1, 1)).unwrap();
    let publication = publications.get_mut(0).unwrap();
    assert_eq!(publication.on(&ETH0), None);
    publication.set(on(ETH0, Announcement::Asked)).unwrap();
    publication.set(on(ETH0, Announcement::Live)).unwrap();
    assert_eq!(standing(publication, &ETH0), Some(Announcement::Live));
    assert_eq!(
        publication.forget(&ETH0).map(|on| on.standing),
        Some(Announcement::Live)
    );
    assert_eq!(publication.forget(&ETH0), None);
}

#[test]
fn publications_are_found_by_request_wire_and_watch() {
    let mut publications = Publications::default();
    let wire = publications.admit(admitted(1, 5)).unwrap();
    assert_eq!(publications.find(1, 5), Some(0));
    assert_eq!(publications.find(1, 6), None);
    assert_eq!(publications.find(2, 5), None);
    assert_eq!(publications.by_wire(wire), Some(0));
    assert_eq!(publications.by_watch(1), Some(0));
    assert_eq!(publications.by_watch(2), None);
    assert_eq!(publications.first_live(), Some(0));
}
