//! Every frame round-trips and is refused whole when malformed; frames cross
//! in fragments and come back together.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};
use tairix_abi::ProcId;
use tairix_smb::file::create::{Access, ShareAccess};
use tairix_smb::file::lease::{LeaseBreak, LeaseState};
use tairix_smb::server::op::{FileAnswer, FileOp};
use tairix_smb::server::{Answer, Limits, Names, Request, ServerConfig, ShareListing, TreeAccess};
use tairix_smb::status::NtStatus;
use tairix_smb::SmbError;

use super::{
    fragment_bytes, fragments, FileKey, FromFiles, FromOpener, FromProtocol, Reassembly, ToFiles,
    ToProtocol, VolumeName, FRAGMENT_MAX, FRAME_MAX,
};

fn notice() -> LeaseBreak {
    LeaseBreak {
        epoch: 9,
        ack_required: true,
        key: [4; 16],
        current: LeaseState::ALL,
        new: LeaseState::READ,
    }
}

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: [7; 16],
        floor: tairix_smb::negotiate::Dialect::Smb300,
        names: Names {
            netbios: String::from("NAS"),
            workgroup: String::from("WORKGROUP"),
            dns: String::from("nas.local"),
            targets: Vec::from([String::from("nas.local")]),
        },
        max_io: 1 << 20,
        limits: Limits::DEFAULT,
    }
}

#[test]
fn every_protocol_frame_round_trips_and_a_byte_too_many_is_refused() {
    let to_protocol = [
        ToProtocol::Start {
            config: config(),
            uptime: Duration64::from_secs(3),
            wall: Time64::from_secs(1_790_000_000),
            seed: [9; 32],
        },
        ToProtocol::Received(Vec::from(*b"bytes")),
        ToProtocol::Answer {
            token: 4,
            answer: Answer::File(Ok(FileAnswer::Done)),
        },
        ToProtocol::Tick(Duration64::from_secs(40)),
        ToProtocol::Shares {
            session: 5,
            shares: Vec::from([ShareListing {
                name: String::from("Docs"),
                remark: String::new(),
            }]),
        },
        ToProtocol::Revoke {
            session: 5,
            share: String::from("Docs"),
        },
        ToProtocol::Expire { session: 6 },
        ToProtocol::Reseed([1; 32]),
        ToProtocol::Clock {
            wall: Time64::from_secs(-1),
            uptime: Duration64::from_secs(7),
        },
        ToProtocol::Pending { token: 12 },
        ToProtocol::LeaseBreak {
            session: 5,
            notice: notice(),
        },
    ];
    for frame in to_protocol {
        let mut bytes = frame.encode().expect("encodes");
        assert_eq!(ToProtocol::decode(&bytes).as_ref(), Ok(&frame));
        bytes.push(0);
        assert_eq!(ToProtocol::decode(&bytes), Err(SmbError::Malformed));
    }
    let from_protocol = [
        FromProtocol::Send(Vec::from(*b"reply")),
        FromProtocol::Request(Request::Challenge { token: 1 }),
        FromProtocol::Deadline(Some(Duration64::from_secs(30))),
        FromProtocol::Deadline(None),
        FromProtocol::WantSeed,
        FromProtocol::Closed,
    ];
    for frame in from_protocol {
        let mut bytes = frame.encode().expect("encodes");
        assert_eq!(FromProtocol::decode(&bytes).as_ref(), Ok(&frame));
        bytes.push(0);
        assert_eq!(FromProtocol::decode(&bytes), Err(SmbError::Malformed));
    }
}

#[test]
fn every_file_and_opener_frame_round_trips_and_a_byte_too_many_is_refused() {
    let to_files = [
        ToFiles::Folder {
            tree: 1,
            grantor: ProcId::from_raw([3; 16]),
            handle: 77,
            access: TreeAccess::ReadOnly,
            volume: VolumeName {
                label: String::from("Home"),
                filesystem: String::from("ARXFS"),
                serial: 0x1234,
            },
        },
        ToFiles::Op {
            token: 2,
            tree: 1,
            op: FileOp::Flush { handle: 3 },
        },
        ToFiles::Admitted {
            token: 2,
            result: Err(NtStatus::SHARING_VIOLATION),
        },
        ToFiles::Admitted {
            token: 2,
            result: Ok(()),
        },
        ToFiles::TreeClosed { tree: 1 },
        ToFiles::Cancel { token: 2 },
        ToFiles::BreakHandles {
            file: FileKey {
                volume: [6; 16],
                node: 8,
            },
            ticket: 3,
        },
    ];
    for frame in to_files {
        let mut bytes = frame.encode().expect("encodes");
        assert_eq!(ToFiles::decode(&bytes).as_ref(), Ok(&frame));
        bytes.push(0);
        assert_eq!(ToFiles::decode(&bytes), Err(SmbError::Malformed));
    }
    let from_files = [
        FromFiles::Folder {
            tree: 1,
            result: Err(NtStatus::BAD_NETWORK_NAME),
        },
        FromFiles::Admit {
            token: 2,
            key: FileKey {
                volume: [5; 16],
                node: 99,
            },
            access: Access::READ_DATA,
            share: ShareAccess::READ,
            directory: true,
        },
        FromFiles::Done {
            token: 2,
            result: Ok(FileAnswer::Written(3)),
        },
        FromFiles::Pending { token: 2 },
        FromFiles::Break { notice: notice() },
        FromFiles::HandlesBroken { ticket: 3 },
    ];
    for frame in from_files {
        let mut bytes = frame.encode().expect("encodes");
        assert_eq!(FromFiles::decode(&bytes).as_ref(), Ok(&frame));
        bytes.push(0);
        assert_eq!(FromFiles::decode(&bytes), Err(SmbError::Malformed));
    }
    for frame in [
        FromOpener::Granted {
            handle: 8,
            access: TreeAccess::ReadWrite,
            volume: VolumeName {
                label: String::from("Data"),
                filesystem: String::from("FAT32"),
                serial: 9,
            },
        },
        FromOpener::Refused(NtStatus::ACCESS_DENIED),
    ] {
        let bytes = frame.encode().expect("encodes");
        assert_eq!(FromOpener::decode(&bytes).as_ref(), Ok(&frame));
    }
    let mut refused_success = FromOpener::Refused(NtStatus::ACCESS_DENIED)
        .encode()
        .expect("encodes");
    refused_success.truncate(1);
    refused_success.push(0);
    assert_eq!(
        FromOpener::decode(&refused_success),
        Err(SmbError::Malformed),
        "a refusal with no status"
    );
}

#[test]
fn a_break_naming_caching_no_lease_holds_or_an_unknown_flag_is_refused() {
    let good = FromFiles::Break { notice: notice() }
        .encode()
        .expect("encodes");
    // The tag, then the epoch: the acknowledgment flag, the key, the states.
    let (flag, current, new) = (3, 20, 24);
    for (at, byte) in [(flag, 2), (current, 0x08), (new, 0x10)] {
        let mut bad = good.clone();
        bad[at] = byte;
        assert_eq!(
            FromFiles::decode(&bad),
            Err(SmbError::Malformed),
            "byte {at}"
        );
    }
    let to_protocol = ToProtocol::LeaseBreak {
        session: 1,
        notice: notice(),
    }
    .encode()
    .expect("encodes");
    let mut bad = to_protocol.clone();
    bad[11] = 7;
    assert_eq!(
        ToProtocol::decode(&bad),
        Err(SmbError::Malformed),
        "the flag after the session"
    );
}

#[test]
fn a_frame_crosses_in_fragments_and_comes_back_whole() {
    for len in [
        0,
        1,
        FRAGMENT_MAX - 1,
        FRAGMENT_MAX,
        FRAGMENT_MAX + 1,
        3 * FRAGMENT_MAX,
    ] {
        let frame: Vec<u8> = (0..len).map(|i| i.to_le_bytes()[0]).collect();
        let mut reassembly = Reassembly::default();
        let mut whole = None;
        let pieces: Vec<(bool, &[u8])> = fragments(&frame).collect();
        assert_eq!(pieces.len(), len.div_ceil(FRAGMENT_MAX).max(1));
        for (index, (more, bytes)) in pieces.iter().enumerate() {
            assert_eq!(*more, index + 1 < pieces.len());
            let fragment = fragment_bytes(*more, bytes).expect("fits");
            let taken = reassembly.take(&fragment).expect("taken");
            assert_eq!(taken.is_some(), !more);
            whole = taken.or(whole);
        }
        assert_eq!(whole, Some(frame), "{len}");
    }
}

#[test]
fn a_fragment_out_of_shape_or_a_frame_past_the_bound_is_refused() {
    let mut reassembly = Reassembly::default();
    assert_eq!(reassembly.take(&[]), Err(SmbError::Malformed));
    assert_eq!(reassembly.take(&[2, 1]), Err(SmbError::Malformed));
    assert_eq!(
        reassembly.take(&[1, 1, 2]),
        Err(SmbError::Malformed),
        "a short fragment that says more follows"
    );
    let full = fragment_bytes(true, &alloc::vec![0; FRAGMENT_MAX]).expect("fits");
    for _ in 0..FRAME_MAX / FRAGMENT_MAX {
        assert_eq!(reassembly.take(&full), Ok(None));
    }
    assert_eq!(
        reassembly.take(&fragment_bytes(false, &[1]).expect("fits")),
        Err(SmbError::Malformed),
        "one byte past the bound"
    );
}
