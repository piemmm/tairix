//! The engine's wire: every request and answer round-trips, decodes to the
//! bytes it came from, and a hostile byte string is refused whole.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};

use super::*;
use crate::file::create::{Access, CreateAction, DiskId, Disposition, ShareAccess};
use crate::file::lease::{LeaseState, LeaseVersion};
use crate::file::name::SharePath;
use crate::file::notify::Action;
use crate::file::FileAttributes;
use crate::server::op::{
    At, Change, Chunk, Copied, Entry, FileAnswer, FileOp, LeaseAsk, LeaseGrant, List, ListClass,
    Listing, LockRange, Metadata, Noticed, NotifyFilter, Open, OpenOptions, Opened, Shape, Volume,
};
use crate::server::{
    Answer, Limits, Names, Request, ServerConfig, ShareListing, SignIn, TreeAccess, Verified,
};
use crate::status::NtStatus;
use crate::wire::{Encoder, Reader};
use crate::SmbError;

fn bytes(encode: impl FnOnce(&mut Encoder)) -> Vec<u8> {
    let mut enc = Encoder::new();
    encode(&mut enc);
    enc.finish().expect("encodes")
}

/// Decode `encoded` whole, then check the value re-encodes to it.
fn whole<T>(
    encoded: &[u8],
    decode: impl Fn(&mut Reader<'_>) -> Result<T, SmbError>,
    encode: impl Fn(&T, &mut Encoder),
) -> T {
    let mut r = Reader::new(encoded);
    let value = decode(&mut r).expect("decodes");
    assert_eq!(r.remaining(), 0, "every byte read");
    assert_eq!(bytes(|enc| encode(&value, enc)), encoded, "canonical");
    value
}

fn path(text: &str) -> SharePath {
    SharePath::parse(text).expect("a path")
}

fn metadata() -> Metadata {
    Metadata {
        created: Time64::new(-86_400, 5).expect("a time"),
        accessed: Time64::from_secs(1_790_000_000),
        written: Time64::new(1_790_000_001, 999_999_999).expect("a time"),
        changed: Time64::from_secs(4_102_444_800),
        size: 1 << 40,
        allocation: (1 << 40) + 4096,
        attributes: FileAttributes::from_bits(0x20),
        file_id: 0x0123_4567_89ab_cdef,
        volume: 7,
        links: 2,
        delete_pending: true,
        owner: 1001,
        group: 100,
        mode: 0o644,
    }
}

fn every_op() -> Vec<FileOp> {
    let mut ops = opens_and_leases();
    ops.extend(byte_ops());
    ops.extend(changes());
    ops
}

/// The operations that open, close or lease, or watch.
fn opens_and_leases() -> Vec<FileOp> {
    Vec::from([
        FileOp::Open(Open {
            handle: 9,
            path: path("Photos\\2026\\beach.jpg"),
            disposition: Disposition::OverwriteIf,
            shape: Shape::File,
            access: Access::READ_DATA.with(Access::DELETE),
            share: ShareAccess::READ.with(ShareAccess::DELETE),
            options: OpenOptions::DELETE_ON_CLOSE.with(OpenOptions::DISK_ID),
            attributes: FileAttributes::from_bits(0x80),
            allocation: Some(65_536),
            lease: Some(LeaseAsk {
                key: [0x4b; 16],
                state: LeaseState::ALL,
                parent: Some([0x50; 16]),
                epoch: 4,
                version: LeaseVersion::Two,
            }),
        }),
        FileOp::Open(Open {
            handle: 1,
            path: SharePath::root(),
            disposition: Disposition::Open,
            shape: Shape::Directory,
            access: Access::READ_DATA,
            share: ShareAccess::from_bits(0),
            options: OpenOptions::from_bits(0),
            attributes: FileAttributes::from_bits(0),
            allocation: None,
            lease: Some(LeaseAsk {
                key: [0x4c; 16],
                state: LeaseState::READ,
                parent: None,
                epoch: 0,
                version: LeaseVersion::One,
            }),
        }),
        FileOp::Close {
            handle: 9,
            metadata: true,
        },
        FileOp::LeaseAck {
            key: [0x4b; 16],
            state: LeaseState::READ.with(LeaseState::HANDLE),
        },
        FileOp::Notify {
            handle: 1,
            filter: NotifyFilter::FILE_NAME.with(NotifyFilter::LAST_WRITE),
            tree: true,
            length: 4096,
        },
    ])
}

/// The operations on an open's bytes, listings and locks.
fn byte_ops() -> Vec<FileOp> {
    Vec::from([
        FileOp::Read {
            handle: 9,
            offset: u64::MAX - 1,
            length: 1 << 20,
        },
        FileOp::Write {
            handle: 9,
            at: At::Offset(4),
            data: Vec::from(*b"bytes"),
        },
        FileOp::Write {
            handle: 9,
            at: At::End,
            data: Vec::new(),
        },
        FileOp::Flush { handle: 9 },
        FileOp::List(List {
            handle: 1,
            pattern: String::from("*.jpg"),
            restart: true,
            single: false,
            class: ListClass::BothDirectory,
            max_bytes: 65_536,
        }),
        FileOp::Stat { handle: 9 },
        FileOp::StatVolume { handle: 1 },
        FileOp::Lock {
            handle: 9,
            ranges: Vec::from([
                LockRange {
                    offset: 0,
                    length: 0,
                    exclusive: true,
                },
                LockRange {
                    offset: u64::MAX,
                    length: 1,
                    exclusive: false,
                },
            ]),
            wait: false,
        },
        FileOp::Unlock {
            handle: 9,
            ranges: Vec::from([(0, 0), (10, 20)]),
        },
        FileOp::SetSparse {
            handle: 9,
            sparse: true,
        },
        FileOp::Zero {
            handle: 9,
            offset: 4096,
            end: 8192,
        },
        FileOp::Allocated {
            handle: 9,
            offset: 0,
            length: u64::MAX,
            max: 64,
        },
        FileOp::Copy {
            source: 9,
            target: 10,
            chunks: Vec::from([Chunk {
                source: 0,
                target: 1 << 20,
                length: 1 << 20,
            }]),
        },
    ])
}

/// A change of every kind.
fn changes() -> Vec<FileOp> {
    Vec::from([
        FileOp::Set {
            handle: 9,
            change: Change::Basic {
                created: Some(Time64::from_secs(-1)),
                accessed: None,
                written: Some(Time64::from_secs(4_102_444_800)),
                changed: None,
                attributes: Some(FileAttributes::from_bits(0x2)),
            },
        },
        FileOp::Set {
            handle: 9,
            change: Change::Rename {
                to: path("Archive\\beach.jpg"),
                replace: true,
            },
        },
        FileOp::Set {
            handle: 9,
            change: Change::Link {
                to: path("beach-link.jpg"),
                replace: false,
            },
        },
        FileOp::Set {
            handle: 9,
            change: Change::Disposition(true),
        },
        FileOp::Set {
            handle: 9,
            change: Change::EndOfFile(0),
        },
        FileOp::Set {
            handle: 9,
            change: Change::Allocation(1 << 33),
        },
    ])
}

fn every_answer() -> Vec<FileResult> {
    Vec::from([
        Ok(FileAnswer::Opened(Opened {
            action: CreateAction::Created,
            metadata: metadata(),
            granted: Access::from_bits(0x0012_019f),
            maximal_access: Some(Access::from_bits(0x001f_01ff)),
            disk_id: Some(DiskId { file: 1, volume: 2 }),
            lease: Some(LeaseGrant {
                state: LeaseState::READ.with(LeaseState::HANDLE),
                epoch: 5,
                parent: Some([0x50; 16]),
                breaking: true,
            }),
        })),
        Ok(FileAnswer::Opened(Opened {
            action: CreateAction::Opened,
            metadata: metadata(),
            granted: Access::READ_DATA,
            maximal_access: None,
            disk_id: None,
            lease: None,
        })),
        Ok(FileAnswer::LeaseAcked(LeaseState::READ)),
        Ok(FileAnswer::Changes(Vec::from([
            Noticed {
                action: Some(Action::Added),
                path: path("new.txt"),
            },
            Noticed {
                action: None,
                path: path("Photos\\old.jpg"),
            },
        ]))),
        Ok(FileAnswer::Closed(Some(metadata()))),
        Ok(FileAnswer::Closed(None)),
        Ok(FileAnswer::Data(Vec::from(*b"contents"))),
        Ok(FileAnswer::Written(5)),
        Ok(FileAnswer::Listing(Listing {
            entries: Vec::from([
                Entry {
                    name: String::from("beach.jpg"),
                    metadata: metadata(),
                },
                Entry {
                    name: String::from("Café"),
                    metadata: metadata(),
                },
            ]),
            no_match: false,
        })),
        Ok(FileAnswer::Listing(Listing {
            entries: Vec::new(),
            no_match: true,
        })),
        Ok(FileAnswer::Metadata(metadata())),
        Ok(FileAnswer::Volume(Volume {
            label: String::from("Home"),
            serial: 0xdead_beef,
            created: Time64::from_secs(0),
            filesystem: String::from("ARXFS"),
            unit: 4096,
            sector: 512,
            total_units: 1 << 30,
            free_units: 1 << 29,
            available_units: 1 << 28,
            max_name: 255,
            case_sensitive: true,
            sparse: true,
            read_only: false,
        })),
        Ok(FileAnswer::Ranges(Vec::from([(0, 4096), (1 << 20, 4096)]))),
        Ok(FileAnswer::Copied(Copied {
            chunks: 3,
            partial: 7,
            total: 3 << 20,
        })),
        Ok(FileAnswer::Done),
        Err(NtStatus::SHARING_VIOLATION),
    ])
}

#[test]
fn every_file_operation_round_trips() {
    for op in every_op() {
        let encoded = bytes(|enc| encode_file_op(&op, enc));
        assert_eq!(whole(&encoded, decode_file_op, encode_file_op), op);
    }
}

#[test]
fn every_file_answer_round_trips() {
    for result in every_answer() {
        let encoded = bytes(|enc| encode_file_result(&result, enc));
        assert_eq!(
            whole(&encoded, decode_file_result, encode_file_result),
            result
        );
    }
}

#[test]
fn every_request_and_answer_round_trips() {
    let requests = [
        Request::Challenge { token: 1 },
        Request::Verify {
            token: 2,
            session: 3,
            sign_in: SignIn {
                user: Vec::from(*b"a\0l\0i\0c\0e\0"),
                domain: Vec::new(),
                server_challenge: [1; 8],
                proof: [2; 16],
                blob: Vec::from([1, 1, 0, 0]),
            },
        },
        Request::Connect {
            token: 3,
            session: u64::MAX - 1,
            share: String::from("Family Photos"),
            tree: 4,
        },
        Request::File {
            token: 4,
            session: 5,
            tree: 6,
            op: FileOp::Flush { handle: 7 },
        },
        Request::Cancel { token: 8 },
        Request::TreeClosed {
            session: 9,
            tree: 10,
        },
        Request::SessionClosed { session: 11 },
        Request::Replaces {
            session: 12,
            previous: 13,
            uid: 1001,
        },
    ];
    for request in requests {
        let encoded = bytes(|enc| encode_request(&request, enc));
        assert_eq!(whole(&encoded, decode_request, encode_request), request);
    }
    let answers = [
        Answer::Challenge([9; 8]),
        Answer::Verified(Ok(Verified {
            uid: 1001,
            session_base_key: [7; 16],
            shares: Vec::from([ShareListing {
                name: String::from("Family Photos"),
                remark: String::new(),
            }]),
        })),
        Answer::Verified(Err(NtStatus::LOGON_FAILURE)),
        Answer::Connected(Ok(TreeAccess::ReadOnly)),
        Answer::Connected(Err(NtStatus::BAD_NETWORK_NAME)),
        Answer::File(Ok(FileAnswer::Written(9))),
    ];
    for answer in answers {
        let encoded = bytes(|enc| encode_answer(&answer, enc));
        assert_eq!(whole(&encoded, decode_answer, encode_answer), answer);
    }
}

#[test]
fn a_configuration_and_the_small_fields_round_trip() {
    let config = ServerConfig {
        server_guid: *b"tairix smb serve",
        floor: crate::negotiate::Dialect::Smb302,
        names: Names {
            netbios: String::from("NAS"),
            workgroup: String::from("WORKGROUP"),
            dns: String::from("nas.local"),
            targets: Vec::from([String::from("nas.local"), String::from("192.0.2.7")]),
        },
        max_io: 1 << 20,
        limits: Limits::DEFAULT,
    };
    let encoded = bytes(|enc| encode_config(&config, enc));
    assert_eq!(whole(&encoded, decode_config, encode_config), config);
    let uptime = Duration64::new(3, 999).expect("a span");
    let encoded = bytes(|enc| encode_uptime(uptime, enc));
    assert_eq!(
        whole(&encoded, decode_uptime, |value, enc| encode_uptime(
            *value, enc
        )),
        uptime
    );
    let shares = Vec::from([ShareListing {
        name: String::from("Docs"),
        remark: String::from("Work"),
    }]);
    let encoded = bytes(|enc| encode_listings(&shares, enc));
    assert_eq!(
        whole(&encoded, decode_listings, |value, enc| encode_listings(
            value, enc
        )),
        shares
    );
}

/// Assert `encoded` is no operation.
fn malformed(encoded: &[u8]) {
    assert!(
        decode_file_op(&mut Reader::new(encoded)).is_err(),
        "{encoded:?}"
    );
}

/// An open of `text` as the engine encodes one, unleased.
fn open_with(text: &str) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.u8(OP_OPEN);
    enc.u64(1);
    enc.u32(u32::try_from(text.len()).expect("fits"));
    enc.bytes(text.as_bytes());
    enc.u32(Disposition::Open.code());
    enc.u8(0);
    enc.u32(Access::READ_DATA.bits());
    enc.u32(0);
    enc.u8(0);
    enc.u32(0);
    enc.u8(0);
    enc.u8(0);
    enc.finish().expect("encodes")
}

#[test]
fn a_lease_ask_or_a_watch_out_of_shape_is_refused() {
    // A lease ask its version cannot carry, of no version, or of no state.
    let leased = |state: u32, parent: bool, epoch: u16, version: u8| {
        let mut encoded = open_with("ok");
        encoded.pop();
        let mut enc = Encoder::new();
        enc.u8(1);
        enc.bytes(&[0x4b; 16]);
        enc.u32(state);
        enc.u8(u8::from(parent));
        if parent {
            enc.bytes(&[0x50; 16]);
        }
        enc.u16(epoch);
        enc.u8(version);
        encoded.extend_from_slice(&enc.finish().expect("encodes"));
        encoded
    };
    assert!(decode_file_op(&mut Reader::new(&leased(1, false, 0, 1))).is_ok());
    assert!(decode_file_op(&mut Reader::new(&leased(7, true, 3, 2))).is_ok());
    malformed(&leased(1, true, 0, 1));
    malformed(&leased(1, false, 1, 1));
    malformed(&leased(1, false, 0, 3));
    malformed(&leased(8, false, 0, 2));
    // A watch asking more than any change response carries.
    let mut enc = Encoder::new();
    enc.u8(OP_NOTIFY);
    enc.u64(1);
    enc.u32(1);
    enc.u8(0);
    enc.u32(u32::try_from(crate::file::notify::MAX_CHANGES + 1).expect("fits"));
    malformed(&enc.finish().expect("encodes"));
}

#[test]
fn a_hostile_byte_string_is_refused_whole() {
    malformed(&[]);
    malformed(&[0]);
    malformed(&[99]);
    // A path escaping its tree, or naming nothing.
    assert!(
        decode_file_op(&mut Reader::new(&open_with("ok\\name"))).is_ok(),
        "the frame itself is sound"
    );
    for text in ["..", "a\\..\\b", "\\abs", "a\\\\b", "a:b", "a\\"] {
        malformed(&open_with(text));
    }
    // A count promising more than the bytes left could hold.
    let mut encoded = bytes(|enc| {
        encode_file_op(
            &FileOp::Unlock {
                handle: 1,
                ranges: Vec::new(),
            },
            enc,
        );
    });
    encoded[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
    malformed(&encoded);
    // A write longer than any the engine asks.
    let mut enc = Encoder::new();
    enc.u8(OP_WRITE);
    enc.u64(1);
    enc.u8(0);
    enc.u32(u32::try_from(crate::file::MAX_IO + 1).expect("fits"));
    malformed(&enc.finish().expect("encodes"));
    // A boolean that is neither, an unknown sharing bit, an error that is not.
    let close = bytes(|enc| {
        encode_file_op(
            &FileOp::Close {
                handle: 1,
                metadata: false,
            },
            enc,
        );
    });
    let mut not_bool = close.clone();
    *not_bool.last_mut().expect("a byte") = 2;
    malformed(&not_bool);
    let unleased = match every_op().remove(0) {
        FileOp::Open(open) => FileOp::Open(Open {
            lease: None,
            ..open
        }),
        other => other,
    };
    let mut encoded = bytes(|enc| encode_file_op(&unleased, enc));
    // From the end: the lease, the allocation, the attributes, the options,
    // the sharing.
    let share_at = encoded.len() - 1 - 9 - 4 - 1 - 4;
    encoded[share_at] = 0x80;
    malformed(&encoded);
    let failure = bytes(|enc| encode_file_result(&Err(NtStatus::ACCESS_DENIED), enc));
    let mut success_as_error = failure.clone();
    success_as_error[1..5].copy_from_slice(&NtStatus::SUCCESS.code().to_le_bytes());
    assert!(decode_file_result(&mut Reader::new(&success_as_error)).is_err());
    // Truncated anywhere.
    for op in every_op() {
        let encoded = bytes(|enc| encode_file_op(&op, enc));
        for cut in 0..encoded.len() {
            assert!(
                decode_file_op(&mut Reader::new(&encoded[..cut])).is_err(),
                "{op:?} cut at {cut}"
            );
        }
    }
}
