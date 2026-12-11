//! Deterministic fuzz harness for the SMB 3 server engine, fed what a hostile
//! client could send.
//!
//! The invariants:
//!
//! * no bytes, before sign-in or after, panic the engine;
//! * a signed-in client's requests, however their bodies are made, never ask
//!   a read-only tree for a change: the test system panics if one does;
//! * a sealed frame with any byte changed is never accepted: the connection
//!   ends, and nothing is answered or asked.
//!
//! A per-run-seeded `Prng` draws noise and request bodies and mutates frames
//! the crate's own client built. A plain `cargo test` runs the
//! [`SMOKE_ITERATIONS`] sweep once from a fresh, logged seed; `cargo xtask
//! fuzz` exports `TAIRIX_FUZZ_BUDGET_SECS` to extend it to a wall-clock
//! budget.

use tairix_abi::time::Duration64;
use tairix_fuzzseed::Prng;
use tairix_smb::client::{Client, Event, Mechanism, Request};
use tairix_smb::crypt::NONCE_SEED_LEN;
use tairix_smb::file::create::{Access, CreateOptions, CreateRequest, Disposition, ShareAccess};
use tairix_smb::file::dir::{ListingFlags, QueryDirectoryRequest};
use tairix_smb::file::info::{Class, QueryInfoRequest, SetInfoRequest};
use tairix_smb::file::io::{CloseRequest, ReadRequest, WriteRequest};
use tairix_smb::file::lock::{LockElement, LockFlags, LockRequest};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::{FileAttributes, FileId, NO_FILE};
use tairix_smb::header::{Command, Flags, HEADER_LEN};
use tairix_smb::ioctl::{IoctlRequest, IS_FSCTL};
use tairix_smb::negotiate::{Dialect, Offer};
use tairix_smb::ntlm::{NtlmCredential, NtlmInitiator, NtlmInputs};
use tairix_smb::server::memory::{
    now, CountingEnv, System, PASSWORD, READ_ONLY_SHARE, SHARE, USER,
};
use tairix_smb::server::{Limits, Names, Server, ServerConfig};
use tairix_smb::wire::Encoder;

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 300;

/// Requests each signed-in connection is sent before a fresh one.
const REQUESTS_PER_CONNECTION: usize = 40;

const HOST: &str = "nas.local";

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: *b"tairix smb fuzz!",
        floor: Dialect::Smb300,
        names: Names {
            netbios: String::from("NAS"),
            workgroup: String::from("WORKGROUP"),
            dns: String::from(HOST),
            targets: vec![String::from(HOST)],
        },
        max_io: 1 << 16,
        limits: Limits::DEFAULT,
    }
}

/// A client signed in to a server, with a read-write and a read-only tree.
struct Rig {
    client: Client,
    server: Server,
    system: System,
    env: CountingEnv,
    trees: [u32; 2],
}

impl Rig {
    /// Carry bytes both ways, answering every request; whether the
    /// connection still stands.
    fn pump(&mut self) -> bool {
        loop {
            let to_server = self.client.take_output();
            if !to_server.is_empty() && self.server.receive(&to_server, &mut self.env).is_err() {
                return false;
            }
            if self.system.serve(&mut self.server, &mut self.env).is_err() {
                return false;
            }
            let to_client = self.server.take_output();
            if to_server.is_empty() && to_client.is_empty() {
                return true;
            }
            if self.client.receive(&to_client).is_err() {
                return false;
            }
        }
    }

    fn new(seed: u64) -> Self {
        let offer = Offer {
            floor: Dialect::Smb300,
            client_guid: [0x11; 16],
            salt: [0x22; 32],
            server_name: String::from(HOST),
        };
        let mut rig = Self {
            client: Client::new(offer).expect("encodes"),
            server: Server::new(config(), Duration64::from_secs(0)),
            system: System::new(),
            env: CountingEnv(seed),
            trees: [0; 2],
        };
        assert!(rig.pump(), "negotiates");
        let credential = NtlmCredential::new(USER, "WORKGROUP", PASSWORD).expect("fits");
        let inputs = NtlmInputs {
            client_challenge: [0xcc; 8],
            now: now(),
        };
        let initiator = NtlmInitiator::new(credential, "cifs/nas.local", inputs).expect("fits");
        rig.client
            .authenticate(Mechanism::Ntlm(initiator), [0x3c; NONCE_SEED_LEN], None)
            .expect("starts");
        assert!(rig.pump(), "signs in");
        for share in [SHARE, READ_ONLY_SHARE] {
            rig.client.connect_tree(share).expect("asks");
            assert!(rig.pump(), "connects");
        }
        for event in core::iter::from_fn(|| rig.client.next_event()) {
            if let Event::TreeConnected { tree, .. } = event {
                let at = usize::from(rig.trees[0] != 0);
                rig.trees[at] = tree.id;
            }
        }
        rig.system.share.put("seed.txt", b"0123456789abcdef");
        rig.system.share.put_directory("dir");
        rig.system.share.put("dir\\seed.txt", b"inner");
        rig
    }
}

/// Names a request may draw, some of them the seeded file's.
const NAMES: &[&str] = &["seed.txt", "new.txt", "dir", "Seed.TXT", "a b"];

fn draw_path(rng: &mut Prng) -> SharePath {
    let mut path = SharePath::root();
    for _ in 0..rng.at_most(2) {
        path = path.join(rng.pick(NAMES)).unwrap_or(path);
    }
    path
}

fn draw_file(rng: &mut Prng, opened: &[FileId]) -> FileId {
    match rng.below(4) {
        0 => NO_FILE,
        1 => {
            let mut id = [0u8; 16];
            for byte in &mut id {
                *byte = rng.next_u8();
            }
            id
        }
        _ => opened
            .get(rng.below(opened.len().max(1)))
            .copied()
            .unwrap_or(NO_FILE),
    }
}

/// A request body drawn for `command`: a valid encoding with drawn fields,
/// or noise. Bodies are written behind a header-sized gap, so the offsets in
/// them count from the message's start as the client sends them.
fn draw_body(rng: &mut Prng, command: Command, opened: &[FileId]) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.zeros(HEADER_LEN);
    if rng.below(5) == 0 {
        for _ in 0..rng.at_most(96) {
            enc.u8(rng.next_u8());
        }
        return behind(enc);
    }
    let file = draw_file(rng, opened);
    match command {
        Command::Create => draw_create(rng, &mut enc),
        Command::Close => CloseRequest {
            post_query: rng.below(2) == 0,
            file_id: file,
        }
        .encode(&mut enc),
        Command::Read => {
            ReadRequest::new(file, u64::from(rng.next_u16()), u32::from(rng.next_u16()))
                .encode(&mut enc);
        }
        Command::Write => {
            let data: Vec<u8> = (0..rng.at_most(64)).map(|_| rng.next_u8()).collect();
            WriteRequest {
                offset: if rng.below(4) == 0 {
                    u64::MAX
                } else {
                    u64::from(rng.next_u16())
                },
                file_id: file,
                write_through: false,
                data: &data,
            }
            .encode(&mut enc);
        }
        Command::QueryDirectory => {
            let mut query = QueryDirectoryRequest::everything(
                ListingFlags::from_bits(rng.next_u8()),
                file,
                u32::from(rng.next_u16()),
            );
            query.class = *rng.pick(&[0x01, 0x02, 0x03, 0x0c, 0x25, 0x26, 0x3c, 0]);
            query.pattern = String::from(*rng.pick(&["*", "*.txt", "<\"*", "seed?txt", ""]));
            query.encode(&mut enc);
        }
        Command::QueryInfo => QueryInfoRequest {
            class: Class::Other(rng.next_u8() % 5, rng.next_u8() % 64),
            output_length: u32::from(rng.next_u16()),
            file_id: file,
            additional: rng.next_u32() & 0xf,
        }
        .encode(&mut enc),
        Command::SetInfo => {
            let buffer: Vec<u8> = (0..rng.at_most(48)).map(|_| rng.next_u8()).collect();
            if let Ok(set) = SetInfoRequest::new(
                Class::Other(rng.next_u8() % 5, rng.next_u8() % 66),
                file,
                |enc| enc.bytes(&buffer),
            ) {
                set.encode(&mut enc);
            }
        }
        Command::Lock => draw_lock(rng, file, &mut enc),
        Command::OplockBreak | Command::ChangeNotify => {
            draw_lease_or_watch(rng, command, file, &mut enc);
        }
        _ => IoctlRequest {
            ctl_code: {
                let any = rng.next_u32();
                *rng.pick(&[
                    0x0009_00c4,
                    0x0009_80c8,
                    0x0009_40cf,
                    0x0014_0078,
                    0x0014_40f2,
                    0x0011_c017,
                    0x0006_0194,
                    any,
                ])
            },
            file_id: file,
            input: (0..rng.at_most(64)).map(|_| rng.next_u8()).collect(),
            max_output_response: u32::from(rng.next_u16()),
            flags: IS_FSCTL,
        }
        .encode(&mut enc),
    }
    behind(enc)
}

/// A lock of one to three drawn ranges.
fn draw_lock(rng: &mut Prng, file: FileId, enc: &mut Encoder) {
    let elements = (0..=rng.at_most(2))
        .map(|_| LockElement {
            offset: u64::from(rng.next_u16()),
            length: u64::from(rng.next_u8()),
            flags: LockFlags::from_bits(rng.next_u32() & 0x17),
        })
        .collect();
    LockRequest {
        sequence: 0,
        file_id: file,
        elements,
    }
    .encode(enc);
}

/// A break acknowledgment — an oplock's now and then, which no client of a
/// lease-only server sends — or a watch of a drawn length.
fn draw_lease_or_watch(rng: &mut Prng, command: Command, file: FileId, enc: &mut Encoder) {
    if command == Command::ChangeNotify {
        enc.u16(32);
        enc.u16(u16::from(rng.below(2) == 0));
        enc.u32(*rng.pick(&[0, 8, 4096, 65_536, 65_537, u32::MAX]));
        enc.bytes(&file);
        enc.u32(rng.next_u32());
        enc.u32(0);
    } else if rng.below(4) == 0 {
        enc.u16(24);
        enc.zeros(6);
        enc.bytes(&file);
    } else {
        let mut key = [0u8; 16];
        key[0] = rng.next_u8() % 3;
        tairix_smb::file::lease::LeaseAck {
            key,
            state: tairix_smb::file::lease::LeaseState::from_bits(rng.next_u32() & 0xf),
        }
        .encode(enc);
    }
}

/// A create: half of them for objects that exist, the rest plausible or
/// anything at all.
fn draw_create(rng: &mut Prng, enc: &mut Encoder) {
    if rng.below(2) == 0 {
        // An open that lands, so the requests after it reach past the
        // FileId into the operations themselves.
        let (path, options) = *rng.pick(&[
            ("seed.txt", 0x40),
            ("dir\\seed.txt", 0),
            ("dir", 0x01),
            ("new.txt", 0x40),
        ]);
        let reads = Access::READ_DATA
            .with(Access::READ_ATTRIBUTES)
            .with(Access::READ_CONTROL);
        let access = if rng.below(2) == 0 {
            reads
        } else {
            reads
                .with(Access::WRITE_DATA)
                .with(Access::APPEND_DATA)
                .with(Access::WRITE_ATTRIBUTES)
                .with(Access::DELETE)
        };
        CreateRequest {
            path: SharePath::parse(path).unwrap_or_default(),
            access,
            attributes: FileAttributes::NONE,
            share: ShareAccess::READ.with(ShareAccess::WRITE),
            disposition: *rng.pick(&[Disposition::Open, Disposition::OpenIf]),
            options: CreateOptions::from_bits(options),
            lease: (rng.below(2) == 0).then(|| {
                let mut key = [0u8; 16];
                key[0] = rng.next_u8() % 3;
                tairix_smb::file::lease::Lease {
                    key,
                    state: tairix_smb::file::lease::LeaseState::from_bits(rng.next_u32() & 0xf),
                    parent: (rng.below(2) == 0).then_some([9; 16]),
                    epoch: rng.next_u16(),
                    breaking: false,
                    version: if rng.below(2) == 0 {
                        tairix_smb::file::lease::LeaseVersion::One
                    } else {
                        tairix_smb::file::lease::LeaseVersion::Two
                    },
                }
            }),
            durable: None,
            maximal_access: rng.below(2) == 0,
            disk_id: rng.below(2) == 0,
        }
        .encode(enc);
        return;
    }

    // Mostly what a client plausibly asks, the rest anything at all.
    let plausible = rng.below(4) != 0;
    let access = if plausible {
        rng.next_u32() & 0x0013_01ff
    } else {
        rng.next_u32()
    };
    let options = if plausible {
        *rng.pick(&[0, 0x40, 0x01, 0x1040])
    } else {
        rng.next_u32() & 0x0000_3fff
    };
    let disposition = *rng.pick(&[
        Disposition::Open,
        Disposition::Open,
        Disposition::OpenIf,
        Disposition::OpenIf,
        Disposition::Create,
        Disposition::Supersede,
        Disposition::Overwrite,
        Disposition::OverwriteIf,
    ]);
    CreateRequest {
        path: draw_path(rng),
        access: Access::from_bits(access),
        attributes: FileAttributes::from_bits(rng.next_u32()),
        share: ShareAccess::from_bits(rng.next_u32() & 7),
        disposition,
        options: CreateOptions::from_bits(options),
        lease: None,
        durable: None,
        maximal_access: rng.below(2) == 0,
        disk_id: rng.below(2) == 0,
    }
    .encode(enc);
}

/// What `enc` wrote after its header-sized gap.
fn behind(enc: Encoder) -> Vec<u8> {
    let bytes = enc.finish().unwrap_or_default();
    bytes
        .get(HEADER_LEN..)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

/// The `FileId`s the creates the client last heard answered.
fn created(rig: &mut Rig) -> Vec<FileId> {
    core::iter::from_fn(|| rig.client.next_event())
        .filter_map(|event| match event {
            Event::Response { message, .. } => {
                tairix_smb::file::create::CreateResponse::decode(&message)
                    .ok()
                    .map(|response| response.file_id)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn signed_in_requests_never_panic_and_never_change_a_read_only_tree() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "signed_in_requests_never_panic_and_never_change_a_read_only_tree",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        let mut rig = Rig::new(rng.next_u64());
        let mut opened: Vec<FileId> = Vec::new();
        for _ in 0..REQUESTS_PER_CONNECTION {
            let command = *rng.pick(&[
                Command::Create,
                Command::Create,
                Command::Close,
                Command::Read,
                Command::Write,
                Command::QueryDirectory,
                Command::QueryInfo,
                Command::SetInfo,
                Command::Lock,
                Command::Ioctl,
                Command::OplockBreak,
                Command::ChangeNotify,
            ]);
            let tree = rig.trees[rng.below(2)];
            let body = draw_body(&mut rng, command, &opened);
            let encode = |enc: &mut Encoder| enc.bytes(&body);
            let flags = if rng.below(6) == 0 {
                Flags::RELATED_OPERATIONS
            } else {
                Flags::NONE
            };
            let request = Request {
                command,
                body: &encode,
                credit_charge: 1 + u16::from(rng.next_u8() % 2),
                flags,
            };
            if rig.client.send(tree, &[request]).is_err() || !rig.pump() {
                break;
            }
            opened.extend(created(&mut rig));
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}

#[test]
fn any_bytes_and_any_changed_sealed_frame_are_refused_without_a_panic() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "any_bytes_and_any_changed_sealed_frame_are_refused_without_a_panic",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        // Noise, shaped like a frame often enough to reach past the framer.
        let mut server = Server::new(config(), Duration64::from_secs(0));
        let mut env = CountingEnv(rng.next_u64());
        for _ in 0..4 {
            let len = rng.at_most(256);
            let mut frame = vec![0, 0, 0, 0];
            frame[2..4].copy_from_slice(&u16::try_from(len).unwrap_or(0).to_be_bytes());
            let shape: &[u8] = rng.pick(&[
                &[0xfe, b'S', b'M', b'B'][..],
                &[0xfd, b'S', b'M', b'B'],
                &[],
            ]);
            frame.extend_from_slice(shape);
            frame.extend((shape.len()..len).map(|_| rng.next_u8()));
            if server.receive(&frame, &mut env).is_err() {
                break;
            }
        }

        // A signed-in client's sealed request, one byte changed.
        let mut rig = Rig::new(rng.next_u64());
        let body = draw_body(&mut rng, Command::Read, &[]);
        let encode = |enc: &mut Encoder| enc.bytes(&body);
        let request = Request {
            command: Command::Read,
            body: &encode,
            credit_charge: 1,
            flags: Flags::NONE,
        };
        rig.client.send(rig.trees[0], &[request]).expect("sends");
        let mut frame = rig.client.take_output();
        let at = 4 + rng.below(frame.len() - 4);
        frame[at] ^= 1 << rng.below(8);
        let refused = rig.server.receive(&frame, &mut rig.env).is_err();
        assert!(refused, "a changed sealed frame was taken at byte {at}");
        assert!(rig.server.take_output().is_empty(), "nothing is answered");
        assert!(
            core::iter::from_fn(|| rig.server.next_request()).all(|request| matches!(
                request,
                tairix_smb::server::Request::SessionClosed { .. }
            )),
            "nothing is asked but the session's end"
        );

        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}

/// The file the wire corpus describes.
fn corpus_metadata() -> tairix_smb::server::op::Metadata {
    use tairix_abi::time::Time64;
    tairix_smb::server::op::Metadata {
        created: Time64::from_secs(-5),
        accessed: Time64::from_secs(0),
        written: Time64::from_secs(1),
        changed: Time64::from_secs(4_102_444_800),
        size: 10,
        allocation: 4096,
        attributes: FileAttributes::from_bits(0x20),
        file_id: 3,
        volume: 4,
        links: 1,
        delete_pending: false,
        owner: 1001,
        group: 100,
        mode: 0o600,
    }
}

/// An operation of each shape the wire corpus mutates.
fn corpus_ops() -> Vec<tairix_smb::server::op::FileOp> {
    use tairix_abi::time::Time64;
    use tairix_smb::file::lease::{LeaseState, LeaseVersion};
    use tairix_smb::server::op::{
        At, Change, Chunk, FileOp, LeaseAsk, LockRange, NotifyFilter, Open, OpenOptions, Shape,
    };
    vec![
        FileOp::Open(Open {
            handle: 1,
            path: SharePath::parse("a\\b.txt").expect("a path"),
            disposition: Disposition::OpenIf,
            shape: Shape::File,
            access: Access::READ_DATA,
            share: ShareAccess::READ,
            options: OpenOptions::MAXIMAL_ACCESS,
            attributes: FileAttributes::NONE,
            allocation: Some(7),
            lease: Some(LeaseAsk {
                key: [3; 16],
                state: LeaseState::READ.with(LeaseState::WRITE),
                parent: Some([4; 16]),
                epoch: 2,
                version: LeaseVersion::Two,
            }),
        }),
        FileOp::LeaseAck {
            key: [3; 16],
            state: LeaseState::READ,
        },
        FileOp::Notify {
            handle: 1,
            filter: NotifyFilter::FILE_NAME,
            tree: false,
            length: 512,
        },
        FileOp::Write {
            handle: 1,
            at: At::Offset(3),
            data: vec![1, 2, 3],
        },
        FileOp::Lock {
            handle: 1,
            ranges: vec![LockRange {
                offset: 1,
                length: 2,
                exclusive: true,
            }],
            wait: true,
        },
        FileOp::Set {
            handle: 1,
            change: Change::Basic {
                created: Some(Time64::from_secs(9)),
                accessed: None,
                written: None,
                changed: None,
                attributes: None,
            },
        },
        FileOp::Copy {
            source: 1,
            target: 2,
            chunks: vec![Chunk {
                source: 0,
                target: 0,
                length: 9,
            }],
        },
    ]
}

/// One encoding of each shape the engine's wire carries, for mutation.
fn wire_corpus() -> Vec<(u8, Vec<u8>)> {
    use tairix_smb::server::op::{FileAnswer, Opened};
    use tairix_smb::server::wire::{
        encode_answer, encode_config, encode_file_op, encode_file_result, encode_request,
    };
    use tairix_smb::server::{Answer, Request as EngineRequest, ShareListing, SignIn, Verified};
    let metadata = corpus_metadata();
    let ops = corpus_ops();
    let mut corpus = Vec::new();
    let mut add = |kind: u8, encode: &dyn Fn(&mut Encoder)| {
        let mut enc = Encoder::new();
        encode(&mut enc);
        corpus.push((kind, enc.finish().expect("encodes")));
    };
    for op in &ops {
        add(0, &|enc| encode_file_op(op, enc));
    }
    add(1, &|enc| {
        encode_file_result(
            &Ok(FileAnswer::Opened(Opened {
                action: tairix_smb::file::create::CreateAction::Created,
                metadata: metadata.clone(),
                granted: Access::READ_DATA,
                maximal_access: None,
                disk_id: None,
                lease: Some(tairix_smb::server::op::LeaseGrant {
                    state: tairix_smb::file::lease::LeaseState::READ,
                    epoch: 1,
                    parent: None,
                    breaking: false,
                }),
            })),
            enc,
        );
    });
    add(1, &|enc| {
        encode_file_result(
            &Ok(FileAnswer::Changes(vec![tairix_smb::server::op::Noticed {
                action: None,
                path: SharePath::parse("x").expect("a path"),
            }])),
            enc,
        );
    });
    add(1, &|enc| {
        encode_file_result(
            &Ok(FileAnswer::Listing(tairix_smb::server::op::Listing {
                entries: vec![tairix_smb::server::op::Entry {
                    name: String::from("x"),
                    metadata: metadata.clone(),
                }],
                no_match: false,
            })),
            enc,
        );
    });
    add(2, &|enc| {
        encode_request(
            &EngineRequest::Verify {
                token: 1,
                session: 2,
                sign_in: SignIn {
                    user: vec![b'a', 0],
                    domain: Vec::new(),
                    server_challenge: [1; 8],
                    proof: [2; 16],
                    blob: vec![1, 1],
                },
            },
            enc,
        );
    });
    add(2, &|enc| {
        encode_request(
            &EngineRequest::File {
                token: 2,
                session: 3,
                tree: 4,
                op: ops[1].clone(),
            },
            enc,
        );
    });
    add(3, &|enc| {
        encode_answer(
            &Answer::Verified(Ok(Verified {
                uid: 1,
                session_base_key: [3; 16],
                shares: vec![ShareListing {
                    name: String::from("s"),
                    remark: String::new(),
                }],
            })),
            enc,
        );
    });
    add(4, &|enc| encode_config(&config(), enc));
    corpus
}

/// Decode `bytes` as `kind`; whatever is taken re-encodes to exactly the
/// bytes it was taken from.
fn wire_check(kind: u8, bytes: &[u8]) {
    use tairix_smb::server::wire::{
        decode_answer, decode_config, decode_file_op, decode_file_result, decode_request,
        encode_answer, encode_config, encode_file_op, encode_file_result, encode_request,
    };
    use tairix_smb::wire::Reader;
    fn canonical<T>(
        bytes: &[u8],
        decode: impl Fn(&mut Reader<'_>) -> Result<T, tairix_smb::SmbError>,
        encode: impl Fn(&T, &mut Encoder),
    ) {
        let mut r = Reader::new(bytes);
        if let Ok(value) = decode(&mut r) {
            let mut enc = Encoder::new();
            encode(&value, &mut enc);
            assert_eq!(
                enc.finish().expect("re-encodes"),
                &bytes[..r.position()],
                "a decoded value re-encodes to its bytes"
            );
        }
    }
    match kind {
        0 => canonical(bytes, decode_file_op, encode_file_op),
        1 => canonical(bytes, decode_file_result, encode_file_result),
        2 => canonical(bytes, decode_request, encode_request),
        3 => canonical(bytes, decode_answer, encode_answer),
        _ => canonical(bytes, decode_config, encode_config),
    }
}

#[test]
fn the_engines_wire_takes_only_what_it_would_write() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "the_engines_wire_takes_only_what_it_would_write",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let corpus = wire_corpus();
    let mut iteration: u64 = 0;
    loop {
        let (kind, seed) = &corpus[rng.below(corpus.len())];
        let mut bytes = seed.clone();
        for _ in 0..=rng.below(4) {
            match rng.below(4) {
                0 if !bytes.is_empty() => {
                    let at = rng.below(bytes.len());
                    bytes[at] = rng.edge_biased_u8();
                }
                1 => bytes.truncate(rng.at_most(bytes.len())),
                2 => bytes.extend((0..rng.at_most(16)).map(|_| rng.next_u8())),
                _ => {}
            }
        }
        wire_check(*kind, &bytes);
        let noise: Vec<u8> = (0..rng.at_most(64)).map(|_| rng.next_u8()).collect();
        wire_check(rng.next_u8() % 5, &noise);
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS * 20 {
            break;
        }
    }
}
