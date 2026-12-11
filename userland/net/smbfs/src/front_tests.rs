//! Unit tests for the front, over the in-memory world of `crate::testing`.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use tairix_abi::net_ipc::if_name_field;
use tairix_abi::netshare_ipc::{
    Connect, Credentials, Endpoint, MountState, NetshareError, NetshareReply, NetshareRequest, Pin,
    Rejection, MOUNTS_MAX,
};
use tairix_abi::sysinfo::MOUNT_SOURCE_MAX;
use tairix_smb::negotiate::Dialect;
use tairix_smb::peer::{PeerConfig, DISK_SHARE, SERVER_GUID};

use super::{Caller, CALLS_MAX, CALL_DEADLINE_NS, CONNECTIONS_MAX, LINGER_NS};
use crate::events::{
    AUTHENTICATION_REJECTED, CONNECTION_ENDED, MOUNTED, PIN_MISMATCH, REQUEST_UNREADABLE, UNMOUNTED,
};
use crate::host::{Resolution, Unresolved};
use crate::testing::{
    alice, bob, connect, mount, nas, program, session, shares, Bench, Hand, Perturb, World, ALICE,
    BOB, ELSEWHERE, NAS, PASSWORD, SILENT,
};
use crate::wire::Report;
use tairix_smb::tree::ShareType;

#[test]
fn a_listing_names_the_disk_shares_and_the_pin_the_connection_reported() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    let reply = bench.reply(ticket);
    let NetshareReply::Shares(listed) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not a listing");
    };
    assert_eq!(
        listed.pin,
        Pin {
            server_guid: SERVER_GUID,
            address: NAS
        }
    );
    let names: Vec<&str> = listed.shares.iter().map(|entry| entry.name).collect();
    assert_eq!(names, [DISK_SHARE]);
    assert_eq!((listed.hidden, listed.unnamed, listed.unlisted), (1, 0, 0));
}

#[test]
fn a_host_named_without_an_address_is_resolved_off_the_loop() {
    let mut bench = Bench::new(nas());
    let unnamed = Connect {
        endpoint: Endpoint {
            address: None,
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &shares(unnamed));
    assert!(bench.unanswered(ticket), "waiting on the lookup");
    let (conn, host) = bench.world().asked.pop().expect("asked");
    assert_eq!(host, "nas.example");
    bench.front.resolved(bench.now, conn, Ok(NAS));
    bench.run();
    let reply = bench.reply(ticket);
    assert!(matches!(
        NetshareReply::decode(&reply),
        Ok(NetshareReply::Shares(_))
    ));

    for (resolution, refusal) in [
        (Err(Unresolved::NoSuchHost), NetshareError::UnknownHost),
        (Err(Unresolved::Unanswered), NetshareError::Unreachable),
        (
            Ok(IpAddr::V4(Ipv4Addr::BROADCAST)),
            NetshareError::UnknownHost,
        ),
    ] {
        let other = Connect {
            credentials: Credentials {
                user: "bob",
                ..unnamed.credentials
            },
            ..unnamed
        };
        let ticket = bench.call(alice(), &shares(other));
        let (conn, _) = bench.world().asked.pop().expect("asked");
        bench
            .front
            .resolved(bench.now, conn, resolution as Resolution);
        bench.run();
        assert_eq!(bench.refusal(ticket), refusal, "{resolution:?}");
    }
}

#[test]
fn a_lookup_answered_after_its_connection_ended_reaches_nothing() {
    let mut bench = Bench::new(nas());
    let unnamed = Connect {
        endpoint: Endpoint {
            address: None,
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let first = bench.call(alice(), &shares(unnamed));
    let (ended, _) = bench.world().asked.pop().expect("asked");
    bench
        .front
        .resolved(bench.now, ended, Err(Unresolved::NoSuchHost));
    bench.run();
    assert_eq!(bench.refusal(first), NetshareError::UnknownHost);

    let second = bench.call(alice(), &shares(unnamed));
    let (live, _) = bench.world().asked.pop().expect("asked");
    assert_eq!(live.index(), ended.index(), "the slot is taken again");
    assert_ne!(live, ended);
    bench.front.resolved(bench.now, ended, Ok(NAS));
    bench.run();
    assert!(
        bench.unanswered(second),
        "the ended connection's answer reached its successor"
    );
    bench.front.resolved(bench.now, live, Ok(NAS));
    bench.run();
    assert!(matches!(
        NetshareReply::decode(&bench.reply(second)),
        Ok(NetshareReply::Shares(_))
    ));
}

#[test]
fn a_server_nothing_answers_at_is_unreachable() {
    let mut bench = Bench::new(nas());
    let away = Connect {
        endpoint: Endpoint {
            address: Some(ELSEWHERE),
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &shares(away));
    assert_eq!(bench.refusal(ticket), NetshareError::Unreachable);
    assert_eq!(bench.world().live(), 0, "the socket is closed");
}

#[test]
fn a_wrong_password_is_the_server_s_rejection_and_is_recorded() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &shares(connect("not the password")));
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Rejected(Rejection::Credentials)
    );
    assert!(bench.logged(AUTHENTICATION_REJECTED));
    assert_eq!(bench.world().live(), 0);
}

#[test]
fn a_listing_and_a_mount_with_the_same_account_share_one_connection() {
    let mut bench = Bench::new(nas());
    let listing = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(listing);
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let (pin, offer) = bench.mounted(ticket);
    assert_eq!(pin.server_guid, SERVER_GUID);
    assert_eq!(bench.world().opened(), 1, "one connection served both");
    assert_eq!(
        bench.world().offers,
        [(
            offer,
            ALICE,
            program(1),
            String::from("//nas.example/share")
        )],
        "offered for the program that asked, which alone may attach it"
    );
    assert_eq!(
        bench.world().watched,
        [session(1), program(1)],
        "its session, and its asker until it attaches the offer"
    );
    assert!(bench.logged(MOUNTED));

    let listed = bench.call(alice(), &NetshareRequest::Mounts);
    let reply = bench.reply(listed);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    let entries: Vec<_> = mounts
        .iter()
        .map(|entry| (entry.offer, entry.host, entry.share, entry.state))
        .collect();
    assert_eq!(
        entries,
        [(offer, "nas.example", DISK_SHARE, MountState::Serving)]
    );
}

#[test]
fn a_share_at_a_link_local_address_is_recorded_as_mount_names_it_back() {
    let link_local = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x10));
    let mut bench = Bench::new(World::serving_at(
        link_local,
        PeerConfig {
            host: "fe80::10",
            ..PeerConfig::new(Dialect::Smb311)
        },
    ));
    let asked = Connect {
        endpoint: Endpoint {
            host: "fe80::10",
            address: Some(link_local),
            interface: Some(if_name_field("eth0").expect("a link")),
            port: tairix_abi::netshare_ipc::SMB_PORT,
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &mount(asked, DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    assert_eq!(
        bench.world().offers,
        [(
            offer,
            ALICE,
            program(1),
            String::from("//[fe80::10%eth0]/share")
        )]
    );
}

#[test]
fn a_mount_sharing_a_connection_keeps_the_spelling_its_caller_gave() {
    let mut bench = Bench::new(nas());
    let listing = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(listing);
    let shouted = Connect {
        endpoint: Endpoint {
            host: "NAS.Example",
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &mount(shouted, DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    assert_eq!(
        bench.world().opened(),
        1,
        "a host's name is matched as DNS matches it"
    );
    assert_eq!(
        bench.world().offers,
        [(
            offer,
            ALICE,
            program(1),
            String::from("//NAS.Example/share")
        )],
        "but each mount is shown as its own caller named it"
    );
    let listed = bench.call(alice(), &NetshareRequest::Mounts);
    let reply = bench.reply(listed);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    let hosts: Vec<&str> = mounts.iter().map(|entry| entry.host).collect();
    assert_eq!(hosts, ["NAS.Example"]);
}

#[test]
fn a_source_longer_than_the_mount_table_shows_is_offered_whole() {
    const LONG: &str = "a-share-server-whose-name-runs-past-what-the-mount-table-shows.example";
    let mut bench = Bench::new(World::serving_at(
        NAS,
        PeerConfig {
            host: LONG,
            ..PeerConfig::new(Dialect::Smb311)
        },
    ));
    let asked = Connect {
        endpoint: Endpoint {
            host: LONG,
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &mount(asked, DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    let source = alloc::format!("//{LONG}/share");
    assert!(source.len() > MOUNT_SOURCE_MAX);
    assert_eq!(
        bench.world().offers,
        [(offer, ALICE, program(1), source)],
        "the kernel cuts what the table cannot show, and marks it cut"
    );
}

#[test]
fn a_session_ending_withdraws_every_mount_made_within_it() {
    let mut bench = Bench::new(nas());
    let principals = u32::try_from(MOUNTS_MAX).expect("small") + 1;
    for uid in 2000..2000 + principals {
        let caller = Caller {
            uid,
            session: Some(session(1)),
            process: program(1),
        };
        let ticket = bench.call(caller, &mount(connect(PASSWORD), DISK_SHARE));
        let _ = bench.mounted(ticket);
    }
    bench.front.peer_exited(bench.now, session(1));
    bench.run();
    assert_eq!(
        bench.world().withdrawn.len(),
        bench.world().offers.len(),
        "more than one pass finds"
    );
    assert_eq!(bench.world().offers.len(), MOUNTS_MAX + 1);
}

#[test]
fn an_offer_its_asker_never_attached_is_abandoned_when_the_asker_ends() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    bench.front.peer_exited(bench.now, program(1));
    bench.run();
    assert_eq!(bench.world().abandoned, [offer]);
    assert!(
        bench.world().withdrawn.is_empty(),
        "abandoned, not withdrawn"
    );
    assert_eq!(bench.world().unwatched, [session(1), program(1)]);
    assert!(bench.logged(UNMOUNTED));
    let listed = bench.call(alice(), &NetshareRequest::Mounts);
    let reply = bench.reply(listed);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    assert!(mounts.is_empty());
}

#[test]
fn an_attached_offer_outlives_its_asker_and_ends_with_its_session() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    bench.world().volume(offer).expect("offered").attached = true;
    bench.front.peer_exited(bench.now, program(1));
    bench.run();
    assert!(bench.world().abandoned.is_empty());
    assert_eq!(
        bench.world().unwatched,
        [program(1)],
        "the asker alone is no longer watched"
    );
    let listed = bench.call(alice(), &NetshareRequest::Mounts);
    let reply = bench.reply(listed);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    assert_eq!(
        mounts.iter().map(|entry| entry.offer).collect::<Vec<_>>(),
        [offer]
    );
    bench.front.peer_exited(bench.now, session(1));
    bench.run();
    assert_eq!(bench.world().withdrawn, [offer]);
    assert_eq!(bench.world().unwatched, [program(1), session(1)]);
}

#[test]
fn a_mount_whose_asker_has_already_ended_is_withdrawn_at_once() {
    let mut bench = Bench::new(nas());
    bench.world().ended.push(program(1));
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(bench.refusal(ticket), NetshareError::Failed);
    let offers: Vec<_> = bench
        .world()
        .offers
        .iter()
        .map(|offered| offered.0)
        .collect();
    assert_eq!(
        bench.world().withdrawn,
        offers,
        "nobody is left to attach it"
    );
}

#[test]
fn a_call_naming_another_password_gets_a_connection_of_its_own() {
    let mut bench = Bench::new(nas());
    let first = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(first);
    let second = bench.call(alice(), &shares(connect("not the password")));
    assert_eq!(
        bench.refusal(second),
        NetshareError::Rejected(Rejection::Credentials)
    );
    assert_eq!(bench.world().opened(), 2, "no ride on another's session");
}

#[test]
fn a_remembered_pin_that_differs_is_refused_before_any_credential_leaves() {
    let mut bench = Bench::new(nas());
    let pinned = Connect {
        pin: Some(Pin {
            server_guid: *b"another server!!",
            address: NAS,
        }),
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &shares(pinned));
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::PinMismatch(Pin {
            server_guid: SERVER_GUID,
            address: NAS
        })
    );
    assert!(bench.logged(PIN_MISMATCH));
    assert_eq!(
        bench.world().authenticated,
        [false],
        "closed unauthenticated"
    );
}

#[test]
fn a_mount_needs_a_login_session_to_end_with() {
    let mut bench = Bench::new(nas());
    let sessionless = Caller {
        uid: ALICE,
        session: None,
        process: program(1),
    };
    let ticket = bench.call(sessionless, &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(bench.refusal(ticket), NetshareError::NoSession);
    assert_eq!(bench.world().opened(), 0);
}

#[test]
fn a_share_mounted_twice_is_refused_as_mounted_and_its_tree_let_go() {
    let mut bench = Bench::new(nas());
    let first = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let _ = bench.mounted(first);
    let again = bench.call(alice(), &mount(connect(PASSWORD), "SHARE"));
    assert_eq!(bench.refusal(again), NetshareError::AlreadyMounted);
    assert_eq!(bench.world().offers.len(), 1);
}

#[test]
fn a_share_the_server_does_not_offer_is_no_such_share() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), "nosuch"));
    assert_eq!(bench.refusal(ticket), NetshareError::NoSuchShare);
    assert!(bench.world().offers.is_empty());
}

#[test]
fn only_its_owner_unmounts_a_mount() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let (_, offer) = bench.mounted(ticket);
    let bob = bob();
    let theirs = bench.call(bob, &NetshareRequest::Unmount { offer });
    assert_eq!(bench.refusal(theirs), NetshareError::NoSuchMount);
    assert!(bench.world().withdrawn.is_empty());
    let own = bench.call(alice(), &NetshareRequest::Unmount { offer });
    let reply = bench.reply(own);
    assert_eq!(NetshareReply::decode(&reply), Ok(NetshareReply::Unmounted));
    assert_eq!(bench.world().withdrawn, [offer]);
    assert_eq!(bench.world().unwatched, [session(1), program(1)]);
    assert!(bench.logged(UNMOUNTED));
}

#[test]
fn the_end_of_a_login_session_withdraws_its_mounts_and_no_others() {
    let mut bench = Bench::new(nas());
    let first = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    let (_, kept) = bench.mounted(first);
    let bob = Caller {
        uid: BOB,
        session: Some(session(7)),
        process: program(7),
    };
    let second = bench.call(bob, &mount(connect(PASSWORD), DISK_SHARE));
    let (_, gone) = bench.mounted(second);
    bench.front.peer_exited(bench.now, session(7));
    bench.run();
    assert_eq!(bench.world().withdrawn, [gone]);
    assert_eq!(bench.world().unwatched, [session(7), program(7)]);
    let listed = bench.call(alice(), &NetshareRequest::Mounts);
    let reply = bench.reply(listed);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    assert_eq!(
        mounts.iter().map(|entry| entry.offer).collect::<Vec<_>>(),
        [kept]
    );
    let theirs = bench.call(bob, &NetshareRequest::Mounts);
    let reply = bench.reply(theirs);
    let NetshareReply::Mounts(mounts) = NetshareReply::decode(&reply).expect("a reply") else {
        panic!("not mounts");
    };
    assert!(mounts.is_empty());
}

#[test]
fn a_mount_whose_session_ended_first_is_withdrawn_at_once() {
    let mut world = nas();
    world.ended.push(session(1));
    let mut bench = Bench::new(world);
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(bench.refusal(ticket), NetshareError::NoSession);
    let offered = bench.world().offers[0].0;
    assert_eq!(bench.world().withdrawn, [offered]);
}

#[test]
fn a_call_that_outlives_its_deadline_is_answered_unreachable() {
    let mut bench = Bench::new(nas());
    let silent = Connect {
        endpoint: Endpoint {
            address: Some(SILENT),
            ..connect(PASSWORD).endpoint
        },
        ..connect(PASSWORD)
    };
    let ticket = bench.call(alice(), &shares(silent));
    assert!(bench.unanswered(ticket));
    assert_eq!(
        bench.front.next_deadline(),
        Some(bench.now + CALL_DEADLINE_NS)
    );
    bench.pass(CALL_DEADLINE_NS - 1);
    assert!(bench.unanswered(ticket));
    bench.pass(1);
    assert_eq!(bench.refusal(ticket), NetshareError::Unreachable);
    assert_eq!(bench.world().live(), 0, "the connection was let go");
    assert_eq!(bench.front.next_deadline(), None);
}

#[test]
fn a_connection_nothing_needs_lingers_then_closes() {
    let mut bench = Bench::new(nas());
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(ticket);
    assert_eq!(bench.world().live(), 1);
    bench.pass(LINGER_NS - 1);
    assert_eq!(bench.world().live(), 1);
    bench.pass(1);
    assert_eq!(bench.world().live(), 0);
    assert_eq!(bench.world().authenticated, [true]);
}

fn silent(user: &str) -> Connect<'_> {
    Connect {
        endpoint: Endpoint {
            address: Some(SILENT),
            ..connect(PASSWORD).endpoint
        },
        credentials: Credentials {
            user,
            ..connect(PASSWORD).credentials
        },
        ..connect(PASSWORD)
    }
}

#[test]
fn a_principal_opens_no_more_connections_than_its_bound() {
    let mut bench = Bench::new(nas());
    let users: Vec<String> = (0..=CONNECTIONS_MAX)
        .map(|at| alloc::format!("user{at}"))
        .collect();
    for user in &users[..CONNECTIONS_MAX] {
        let ticket = bench.call(alice(), &shares(silent(user)));
        assert!(bench.unanswered(ticket));
    }
    assert_eq!(bench.world().opened(), CONNECTIONS_MAX);
    let over = bench.call(alice(), &shares(silent(&users[CONNECTIONS_MAX])));
    assert_eq!(bench.refusal(over), NetshareError::Limit);
    assert_eq!(bench.world().opened(), CONNECTIONS_MAX);
    let bob = bob();
    let theirs = bench.call(bob, &shares(silent("bob")));
    assert!(
        bench.unanswered(theirs),
        "another principal's bound is its own"
    );
}

#[test]
fn a_principal_has_no_more_calls_waiting_than_its_bound() {
    let mut bench = Bench::new(nas());
    for _ in 0..CALLS_MAX {
        let ticket = bench.call(alice(), &shares(silent("alice")));
        assert!(bench.unanswered(ticket));
    }
    assert_eq!(
        bench.world().opened(),
        1,
        "every call shares one connection"
    );
    let over = bench.call(alice(), &shares(silent("alice")));
    assert_eq!(bench.refusal(over), NetshareError::Limit);
}

#[test]
fn an_unreadable_request_is_answered_unreadable_and_recorded() {
    let mut bench = Bench::new(nas());
    let mut request = alloc::vec![0x55; 12];
    bench.front.call(bench.now, 9, alice(), &mut request);
    assert!(request.iter().all(|&byte| byte == 0), "erased");
    let reply = bench.reply(9);
    assert_eq!(NetshareReply::decode(&reply), Ok(NetshareReply::Unreadable));
    assert!(bench.logged(REQUEST_UNREADABLE));
}

#[test]
fn a_worker_that_writes_what_no_worker_writes_costs_only_its_connection() {
    let mut world = nas();
    world.hands.push_back(Hand::Liar);
    let mut bench = Bench::new(world);
    let lied = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(bench.refusal(lied), NetshareError::Protocol);
    assert_eq!(bench.world().live(), 0);
    let honest = bench.call(alice(), &shares(connect(PASSWORD)));
    let reply = bench.reply(honest);
    assert!(matches!(
        NetshareReply::decode(&reply),
        Ok(NetshareReply::Shares(_))
    ));
}

/// A worker reporting, for each report `swap` names, the one it returns.
fn swapping(swap: fn(&Report<'_>) -> Option<Report<'static>>) -> Hand {
    let perturb: Perturb = Box::new(move |frame, out| {
        let swapped = Report::decode(frame).ok().as_ref().and_then(swap);
        match swapped {
            Some(report) => {
                let mut bytes = Vec::new();
                report.encode(&mut bytes).expect("encodes");
                out.frame(&bytes)
            }
            None => out.frame(frame),
        }
    });
    Hand::Chaos(Box::default(), perturb)
}

#[test]
fn a_call_answered_with_a_report_for_another_kind_of_call_is_refused_and_costs_its_connection() {
    let mut world = nas();
    world.hands.push_back(swapping(|report| match *report {
        Report::Listed { request, .. } => Some(Report::Connected {
            request,
            tree: 1,
            kind: ShareType::Disk,
        }),
        _ => None,
    }));
    world.hands.push_back(swapping(|report| match *report {
        Report::Connected { request, .. } => Some(Report::Listed {
            request,
            hidden: 0,
            unnamed: 0,
            unlisted: 0,
        }),
        _ => None,
    }));
    world.hands.push_back(swapping(|report| match *report {
        Report::Connected { request, .. } => Some(Report::Share {
            request,
            name: "share",
            special: false,
            remark: "",
        }),
        _ => None,
    }));
    let mut bench = Bench::new(world);
    let listing = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.refusal(listing),
        NetshareError::Protocol,
        "a tree for a listing"
    );
    let mounting = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(
        bench.refusal(mounting),
        NetshareError::Protocol,
        "a listing for a mount"
    );
    let sharing = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(
        bench.refusal(sharing),
        NetshareError::Protocol,
        "a share for a mount"
    );
    assert_eq!(bench.world().live(), 0);
    assert!(bench.logged(CONNECTION_ENDED));
}

/// A mount the kernel refuses for the caller's offers waiting unattached is
/// answered as the limit it is, not as the service failing.
#[test]
fn a_mount_past_the_kernel_s_offer_limit_is_refused_as_a_limit() {
    let mut bench = Bench::new(nas());
    bench.world().offer_refusal = Some(tairix_abi::Errno::LimitExceeded);
    let ticket = bench.call(alice(), &mount(connect(PASSWORD), DISK_SHARE));
    assert_eq!(bench.refusal(ticket), NetshareError::Limit);
}

#[test]
fn the_machine_floor_binds_every_connection_above_what_a_call_asked() {
    use tairix_abi::netshare_ipc::{DialectFloor, Shortfall};
    let mut bench = Bench::new(World::serving(PeerConfig::new(Dialect::Smb302)));
    bench.move_floor(DialectFloor::Smb311);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Unsupported(Shortfall::Dialect),
        "a server speaking 3.0.2 is not reached under a 3.1.1 floor, though the call asked 3.0"
    );
    bench.move_floor(DialectFloor::Smb300);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert!(matches!(
        NetshareReply::decode(&bench.reply(ticket)),
        Ok(NetshareReply::Shares(_))
    ));
}

#[test]
fn a_floor_that_cannot_be_read_holds_the_connection_to_the_strictest() {
    use tairix_abi::netshare_ipc::Shortfall;
    let mut bench = Bench::new(World::serving(PeerConfig::new(Dialect::Smb302)));
    bench.world().floor_unread = Some(tairix_procinfo::ConfigReading::Unavailable);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Unsupported(Shortfall::Dialect),
        "an unread policy is never taken for one weaker than the strictest"
    );
    bench.world().floor_unread = None;
    let asked = bench.world().floor_asked;
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.world().floor_asked,
        asked,
        "a refused read is not asked again before its backoff"
    );
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Unsupported(Shortfall::Dialect)
    );
    bench.pass(crate::front::RETRY_FIRST_NS);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert!(
        matches!(
            NetshareReply::decode(&bench.reply(ticket)),
            Ok(NetshareReply::Shares(_))
        ),
        "the next connection asks again, and is held to the policy read"
    );
}

#[test]
fn a_connection_waits_for_a_floor_being_read_and_is_held_to_its_answer() {
    use tairix_abi::netshare_ipc::{DialectFloor, Shortfall};
    let mut bench = Bench::new(World::serving(PeerConfig::new(Dialect::Smb302)));
    bench.world().floor_deferred = true;
    bench.front.configuration_moved(bench.now);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert!(
        bench
            .world()
            .replies
            .iter()
            .all(|(answered, _)| *answered != ticket),
        "nothing negotiates before the floor in force is known"
    );
    bench.world().floor = DialectFloor::Smb311;
    bench.answer_floor();
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Unsupported(Shortfall::Dialect),
        "held to the floor read, never one from before it"
    );
}

/// One answer releases every connection waiting on it, in turns no longer
/// than a wake's, so the loop is never held from its calls.
#[test]
fn one_floor_answer_releases_every_connection_waiting_on_it() {
    use super::FLOORING_PER_WAKE;
    let mut bench = Bench::new(nas());
    bench.world().floor_deferred = true;
    bench.front.configuration_moved(bench.now);
    let tickets: Vec<u64> = (0..=FLOORING_PER_WAKE)
        .map(|at| {
            let caller = Caller {
                uid: 2_000 + u32::try_from(at).expect("a small count"),
                ..alice()
            };
            bench.call(caller, &shares(connect(PASSWORD)))
        })
        .collect();
    assert!(
        bench.world().replies.is_empty(),
        "every connection waits for the floor"
    );
    bench.answer_floor();
    for ticket in tickets {
        assert!(
            matches!(
                NetshareReply::decode(&bench.reply(ticket)),
                Ok(NetshareReply::Shares(_))
            ),
            "{ticket} was released"
        );
    }
}

/// Until a served store states a floor, every connection is held to the
/// strictest: the image's default is not the administrator's word.
#[test]
fn a_store_not_yet_served_holds_connections_to_the_strictest() {
    use tairix_abi::netshare_ipc::Shortfall;
    let mut bench = Bench::new(World::serving(PeerConfig::new(Dialect::Smb302)));
    bench.world().floor_unread = Some(tairix_procinfo::ConfigReading::NotServed);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.refusal(ticket),
        NetshareError::Unsupported(Shortfall::Dialect)
    );
    bench.world().floor_unread = None;
    bench.move_floor(tairix_abi::netshare_ipc::DialectFloor::Smb300);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert!(matches!(
        NetshareReply::decode(&bench.reply(ticket)),
        Ok(NetshareReply::Shares(_))
    ));
}

/// With no word of the configuration moving to come, every connection reads
/// the floor as it then stands.
#[test]
fn an_unfollowed_configuration_is_read_for_every_connection() {
    let mut bench = Bench::new(nas());
    bench.front.configuration_unfollowed();
    let asked = bench.world().floor_asked;
    let first = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(first);
    let second = bench.call(bob(), &shares(connect(PASSWORD)));
    let _ = bench.reply(second);
    assert_eq!(bench.world().floor_asked, asked + 2);
}

/// The client speaks first: a server that sends before it is negotiated with
/// breaks the protocol, and is never taken for a fault of the service's own.
#[test]
fn a_server_speaking_before_it_is_negotiated_with_breaks_the_protocol() {
    let mut bench = Bench::new(nas());
    bench.world().floor_deferred = true;
    bench.front.configuration_moved(bench.now);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    let socket = bench
        .world()
        .sockets
        .iter_mut()
        .flatten()
        .next()
        .expect("a socket");
    socket
        .pending
        .push_back(crate::testing::Pending::Data(alloc::vec![
            0xFE, b'S', b'M', b'B'
        ]));
    bench.run();
    assert_eq!(bench.refusal(ticket), NetshareError::Protocol);
}

#[test]
fn a_move_while_the_floor_is_read_is_read_again() {
    use tairix_abi::netshare_ipc::DialectFloor;
    let mut bench = Bench::new(nas());
    bench.world().floor_deferred = true;
    bench.front.configuration_moved(bench.now);
    let asked = bench.world().floor_asked;
    bench.front.configuration_moved(bench.now);
    assert_eq!(bench.world().floor_asked, asked, "one read at a time");
    bench.world().floor = DialectFloor::Smb311;
    bench.answer_floor();
    assert_eq!(
        bench.world().floor_asked,
        asked + 1,
        "what a read taken before the move answered may be stale"
    );
}

#[test]
fn a_worker_settling_below_the_floor_it_was_asked_costs_its_connection() {
    let mut world = nas();
    world.hands.push_back(swapping(|report| match *report {
        Report::Negotiated {
            server_guid,
            leasing,
            ..
        } => Some(Report::Negotiated {
            server_guid,
            dialect: Dialect::Smb300,
            leasing,
        }),
        _ => None,
    }));
    let mut bench = Bench::new(world);
    bench.move_floor(tairix_abi::netshare_ipc::DialectFloor::Smb302);
    let ticket = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(bench.refusal(ticket), NetshareError::Protocol);
}

#[test]
fn a_raised_floor_shares_no_connection_settled_below_it() {
    use tairix_abi::netshare_ipc::{DialectFloor, Shortfall};
    let mut bench = Bench::new(World::serving(PeerConfig::new(Dialect::Smb302)));
    let first = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(first);
    bench.move_floor(DialectFloor::Smb311);
    let second = bench.call(alice(), &shares(connect(PASSWORD)));
    assert_eq!(
        bench.refusal(second),
        NetshareError::Unsupported(Shortfall::Dialect),
        "a connection settled on 3.0.2 serves no call held to 3.1.1"
    );
    assert_eq!(bench.world().opened(), 2);
}

#[test]
fn a_raised_floor_shares_a_connection_settled_above_it() {
    use tairix_abi::netshare_ipc::DialectFloor;
    let mut bench = Bench::new(nas());
    let first = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(first);
    bench.move_floor(DialectFloor::Smb311);
    let second = bench.call(alice(), &shares(connect(PASSWORD)));
    let _ = bench.reply(second);
    assert_eq!(
        bench.world().opened(),
        1,
        "the connection settled on 3.1.1 already, which the raised floor allows"
    );
}
