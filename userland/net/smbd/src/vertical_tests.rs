//! `smbd` end to end in one process: the crate's own SMB client against the
//! protocol worker, the front and a file worker per session, every frame
//! crossing as it would between the processes, over a filesystem held in
//! memory and a kernel that verifies one account.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::ntlm::{NtlmVerified, NtlmVerifyRequest};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::{Errno, FileKind, ProcId};
use tairix_collections::HashMap;
use tairix_hash::{BuildFastHash, HashSeed};
use tairix_log::{EventId, Field, Level};
use tairix_sandbox::proto::ProtoError;
use tairix_sandbox::session::{FrameOut, SessionService};
use tairix_shareconfig::SharesConfig;
use tairix_smb::client::{Client, Event, Mechanism, Request as ClientRequest, Tree};
use tairix_smb::crypt::NONCE_SEED_LEN;
use tairix_smb::file::create::{Access, CreateOptions, CreateRequest, Disposition, ShareAccess};
use tairix_smb::file::io::{ReadRequest, ReadResponse, WriteRequest};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::{FileAttributes, NO_FILE};
use tairix_smb::header::{Command, Flags, Header};
use tairix_smb::negotiate::{Dialect, Offer};
use tairix_smb::ntlm::{NtlmCredential, NtlmInitiator, NtlmInputs};
use tairix_smb::server::memory::{now, verify_proof, PASSWORD, USER};
use tairix_smb::server::{Limits, Names, ServerConfig, SignIn, Token};
use tairix_smb::status::NtStatus;

use crate::files::Files;
use crate::frames::{
    fragment_bytes, fragments, FromOpener, FromProtocol, Reassembly, ToFiles, ToProtocol,
    VolumeName,
};
use crate::front::{Commons, ConnKey, Connection, Host, Notice, Port};
use crate::opener::decide;
use crate::protocol::{Clock, Protocol};
use crate::shares::Account;
use crate::testing::MemoryFs;

const DOCUMENT: &str = "share.photos.name Family Photos\n\
    share.photos.path /Users/alice/Pictures\n\
    share.photos.user.1001 rw\n\
    share.view.name Viewing\n\
    share.view.path /Users/alice/Pictures\n\
    share.view.user.1001 ro\n\
    share.closed.name Closed\n\
    share.closed.path /Users/alice/Pictures\n\
    share.closed.others none\n";

const HOST: &str = "nas.local";

struct FixedClock;

impl Clock for FixedClock {
    fn uptime(&self) -> Duration64 {
        Duration64::from_secs(10)
    }
}

/// What the front asked of the world outside it, waiting to be carried.
#[derive(Default)]
struct Outbound {
    to_protocol: Vec<ToProtocol>,
    to_client: Vec<u8>,
    to_files: Vec<(u64, ToFiles)>,
    openers: Vec<(Token, u32, String)>,
}

struct WorldHost {
    out: Rc<RefCell<Outbound>>,
    random: u8,
}

impl Host for WorldHost {
    type Files = u64;
    type Opener = Token;

    fn uptime(&self) -> Duration64 {
        Duration64::from_secs(10)
    }

    fn wall(&self) -> Time64 {
        now()
    }

    fn random(&mut self, out: &mut [u8]) {
        for byte in out {
            self.random = self.random.wrapping_mul(31).wrapping_add(7);
            *byte = self.random;
        }
    }

    fn to_protocol(&mut self, frame: &ToProtocol) {
        let copy = ToProtocol::decode(&frame.encode().expect("encodes")).expect("decodes");
        self.out.borrow_mut().to_protocol.push(copy);
    }

    fn to_client(&mut self, bytes: &[u8]) {
        self.out.borrow_mut().to_client.extend_from_slice(bytes);
    }

    fn verify(&mut self, request: &NtlmVerifyRequest<'_>) -> Result<NtlmVerified, Errno> {
        let sign_in = SignIn {
            user: request.user.to_vec(),
            domain: request.domain.to_vec(),
            server_challenge: request.server_challenge,
            proof: request.proof,
            blob: request.blob.to_vec(),
        };
        let verified = verify_proof(&sign_in).map_err(|_| Errno::PermissionDenied)?;
        NtlmVerified::new(
            (verified.uid, verified.uid, &[]),
            verified.session_base_key,
            None,
        )
    }

    fn spawn_files(&mut self, session: u64, _uid: u32) -> Result<(u64, ProcId), Errno> {
        Ok((session, ProcId::from_raw([0xf1; 16])))
    }

    fn to_files(&mut self, files: &u64, frame: &ToFiles) {
        let copy = ToFiles::decode(&frame.encode().expect("encodes")).expect("decodes");
        self.out.borrow_mut().to_files.push((*files, copy));
    }

    fn end_files(&mut self, _files: u64) {}

    fn spawn_opener(
        &mut self,
        token: Token,
        uid: u32,
        share: &str,
        _recipient: ProcId,
    ) -> Result<(Token, ProcId), Errno> {
        self.out
            .borrow_mut()
            .openers
            .push((token, uid, String::from(share)));
        Ok((token, ProcId::from_raw([0x0e; 16])))
    }

    fn end_opener(&mut self, _opener: Token) {}

    fn log(&self, _level: Level, _id: EventId, _message: &str, _fields: &[Field<'_>]) {}
}

struct WorldPort {
    commons: RefCell<Commons>,
    posted: RefCell<Vec<(ConnKey, Notice)>>,
}

impl Port for WorldPort {
    fn commons<R>(&self, f: impl FnOnce(&mut Commons) -> R) -> R {
        f(&mut self.commons.borrow_mut())
    }

    fn post(&self, to: ConnKey, notice: Notice) {
        self.posted.borrow_mut().push((to, notice));
    }
}

#[derive(Default)]
struct Collected(Vec<Vec<u8>>);

impl FrameOut for Collected {
    fn frame(&mut self, payload: &[u8]) -> Result<(), ProtoError> {
        self.0.push(payload.to_vec());
        Ok(())
    }
}

/// One client's connection, every role in it.
struct World {
    key: ConnKey,
    client: Client,
    protocol: Protocol<FixedClock>,
    connection: Connection<WorldHost>,
    host: WorldHost,
    out: Rc<RefCell<Outbound>>,
    files: HashMap<u64, Files<MemoryFs>, BuildFastHash>,
    fs: MemoryFs,
    reassembly: Reassembly,
}

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: [9; 16],
        floor: Dialect::Smb300,
        names: Names {
            netbios: String::from("NAS"),
            workgroup: String::from("WORKGROUP"),
            dns: String::from(HOST),
            targets: Vec::from([String::from(HOST)]),
        },
        max_io: 1 << 20,
        limits: Limits::DEFAULT,
    }
}

fn port() -> WorldPort {
    let mut commons = Commons::new(HashSeed::from_words(1, 2));
    commons.set_config(Arc::new(SharesConfig::parse(DOCUMENT).expect("parses")));
    WorldPort {
        commons: RefCell::new(commons),
        posted: RefCell::new(Vec::new()),
    }
}

impl World {
    fn new(key: ConnKey, fs: &MemoryFs) -> Self {
        let out = Rc::new(RefCell::new(Outbound::default()));
        let mut host = WorldHost {
            out: Rc::clone(&out),
            random: u8::try_from(key).unwrap_or(1),
        };
        let connection = Connection::start(
            key,
            [0; 16],
            config(),
            HashSeed::from_words(3, 4),
            &mut host,
        );
        let offer = Offer {
            floor: Dialect::Smb300,
            client_guid: [u8::try_from(key).unwrap_or(1); 16],
            salt: [0x22; 32],
            server_name: String::from(HOST),
        };
        Self {
            key,
            client: Client::new(offer).expect("encodes"),
            protocol: Protocol::new(FixedClock),
            connection,
            host,
            out,
            files: HashMap::with_hasher(BuildFastHash::new()),
            fs: fs.clone(),
            reassembly: Reassembly::default(),
        }
    }

    /// Carry everything every role has to say until none has more.
    fn pump(&mut self, port: &WorldPort) {
        loop {
            let mut moved = false;
            let bytes = self.client.take_output();
            if !bytes.is_empty() {
                self.connection.received(&mut self.host, &bytes);
                moved = true;
            }
            let to_protocol = core::mem::take(&mut self.out.borrow_mut().to_protocol);
            for frame in to_protocol {
                moved = true;
                for report in self.feed_protocol(&frame) {
                    self.connection.protocol(&mut self.host, port, report);
                }
            }
            let to_client = core::mem::take(&mut self.out.borrow_mut().to_client);
            if !to_client.is_empty() {
                moved = true;
                self.client
                    .receive(&to_client)
                    .expect("the client reads it");
            }
            let to_files = core::mem::take(&mut self.out.borrow_mut().to_files);
            for (session, frame) in to_files {
                moved = true;
                if !self.files.contains_key(&session) {
                    self.files
                        .try_insert(session, Files::new(self.fs.clone()))
                        .expect("room");
                }
                let files = self.files.get_mut(&session).expect("a file worker");
                files.answer(frame, Duration64::from_secs(1));
                for reply in files.take_frames() {
                    self.connection.files(&mut self.host, port, session, reply);
                }
            }
            let openers = core::mem::take(&mut self.out.borrow_mut().openers);
            for (token, uid, share) in openers {
                moved = true;
                let config = port.commons(|commons| commons.config());
                let account = Account {
                    uid,
                    gid: uid,
                    groups: Vec::new(),
                };
                let report = match decide(&config, &share, &account) {
                    Ok((_, access)) => FromOpener::Granted {
                        handle: 1,
                        access,
                        volume: VolumeName {
                            label: String::from("Home"),
                            filesystem: String::from("ARXFS"),
                            serial: 1,
                        },
                    },
                    Err(status) => FromOpener::Refused(status),
                };
                self.connection.opener(&mut self.host, token, report);
            }
            if !moved {
                return;
            }
        }
    }

    fn feed_protocol(&mut self, frame: &ToProtocol) -> Vec<FromProtocol> {
        let bytes = frame.encode().expect("encodes");
        let mut out = Collected::default();
        for (more, piece) in fragments(&bytes) {
            self.protocol
                .handle(&fragment_bytes(more, piece).expect("fits"), &mut out);
        }
        out.0
            .iter()
            .filter_map(|fragment| self.reassembly.take(fragment).expect("a fragment"))
            .map(|frame| FromProtocol::decode(&frame).expect("a frame"))
            .collect()
    }

    fn events(&mut self) -> Vec<Event> {
        core::iter::from_fn(|| self.client.next_event()).collect()
    }

    fn signed_in(key: ConnKey, fs: &MemoryFs, port: &WorldPort) -> Self {
        let mut world = Self::new(key, fs);
        world.pump(port);
        assert_eq!(world.events(), [Event::Negotiated]);
        let credential = NtlmCredential::new(USER, "WORKGROUP", PASSWORD).expect("fits");
        let inputs = NtlmInputs {
            client_challenge: [0xcc; 8],
            now: now(),
        };
        let initiator = NtlmInitiator::new(credential, "cifs/nas.local", inputs).expect("fits");
        world
            .client
            .authenticate(Mechanism::Ntlm(initiator), [0x3c; NONCE_SEED_LEN], None)
            .expect("starts");
        world.pump(port);
        assert!(
            matches!(world.events()[..], [Event::Established { .. }]),
            "signed in through the front's challenge and the kernel"
        );
        world
    }

    fn tree(&mut self, port: &WorldPort, share: &str) -> Result<Tree, NtStatus> {
        let ticket = self.client.connect_tree(share).expect("asks");
        self.pump(port);
        match self.events().pop() {
            Some(Event::TreeConnected { ticket: t, tree }) if t == ticket => Ok(tree),
            Some(Event::TreeRefused { ticket: t, status }) if t == ticket => Err(status),
            other => panic!("{other:?}"),
        }
    }

    /// Send `requests` as one compound on `tree`; each response's status and
    /// body.
    fn call(
        &mut self,
        port: &WorldPort,
        tree: u32,
        requests: &[ClientRequest<'_>],
    ) -> Vec<(NtStatus, Vec<u8>)> {
        self.client.send(tree, requests).expect("sends");
        self.pump(port);
        self.responses()
    }

    /// The responses the client has had since last asked, each status and
    /// body.
    fn responses(&mut self) -> Vec<(NtStatus, Vec<u8>)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::Response { message, .. } => {
                    let status = Header::decode(&message).expect("a header").status;
                    Some((status, message.to_vec()))
                }
                _ => None,
            })
            .collect()
    }
}

/// Carry every connection's notices to the connection named until none moves,
/// pumping each.
fn settle(port: &WorldPort, worlds: &mut [&mut World]) {
    loop {
        for world in worlds.iter_mut() {
            world.pump(port);
        }
        let posted = core::mem::take(&mut *port.posted.borrow_mut());
        if posted.is_empty() {
            return;
        }
        for (to, notice) in posted {
            if let Some(world) = worlds.iter_mut().find(|world| world.key == to) {
                world.connection.notice(&mut world.host, port, notice);
            }
        }
    }
}

fn create(
    name: &str,
    access: Access,
    share: ShareAccess,
    disposition: Disposition,
) -> CreateRequest {
    CreateRequest {
        path: SharePath::parse(name).expect("a path"),
        access,
        attributes: FileAttributes::NONE,
        share,
        disposition,
        options: CreateOptions::NON_DIRECTORY_FILE,
        lease: None,
        durable: None,
        maximal_access: false,
        disk_id: false,
    }
}

fn single(command: Command, body: tairix_smb::connection::Body<'_>) -> ClientRequest<'_> {
    ClientRequest {
        command,
        body,
        credit_charge: 1,
        flags: Flags::NONE,
    }
}

fn related(command: Command, body: tairix_smb::connection::Body<'_>) -> ClientRequest<'_> {
    ClientRequest {
        flags: Flags::RELATED_OPERATIONS,
        ..single(command, body)
    }
}

#[test]
fn a_file_written_through_every_role_lands_and_reads_back() {
    let fs = MemoryFs::new(true);
    let port = port();
    let mut world = World::signed_in(1, &fs, &port);
    let tree = world.tree(&port, "family photos").expect("connects").id;
    let make = create(
        "Beach.txt",
        Access::READ_DATA.with(Access::WRITE_DATA),
        ShareAccess::READ,
        Disposition::Create,
    );
    let write = WriteRequest {
        offset: 0,
        file_id: NO_FILE,
        write_through: false,
        data: b"sand and sea",
    };
    let read = ReadRequest::new(NO_FILE, 5, 3);
    let (encode_make, encode_write, encode_read) = (
        |enc: &mut tairix_smb::wire::Encoder| make.encode(enc),
        |enc: &mut tairix_smb::wire::Encoder| write.encode(enc),
        |enc: &mut tairix_smb::wire::Encoder| read.encode(enc),
    );
    let answers = world.call(
        &port,
        tree,
        &[
            single(Command::Create, &encode_make),
            related(Command::Write, &encode_write),
            related(Command::Read, &encode_read),
        ],
    );
    let statuses: Vec<NtStatus> = answers.iter().map(|(status, _)| *status).collect();
    assert_eq!(statuses, [NtStatus::SUCCESS; 3]);
    let data = ReadResponse::decode(&answers[2].1).expect("a read").data;
    assert_eq!(data, b"and");
    assert_eq!(fs.file("Beach.txt"), Some(b"sand and sea".to_vec()));
}

#[test]
fn a_read_only_share_refuses_a_change_and_a_closed_one_refuses_the_tree() {
    let fs = MemoryFs::new(true);
    fs.put("kept.txt", FileKind::Regular, b"keep");
    let port = port();
    let mut world = World::signed_in(1, &fs, &port);
    let tree = world.tree(&port, "Viewing").expect("connects").id;
    let overwrite = create(
        "kept.txt",
        Access::READ_DATA.with(Access::WRITE_DATA),
        ShareAccess::READ,
        Disposition::OverwriteIf,
    );
    let encode = |enc: &mut tairix_smb::wire::Encoder| overwrite.encode(enc);
    let answers = world.call(&port, tree, &[single(Command::Create, &encode)]);
    assert_eq!(answers[0].0, NtStatus::ACCESS_DENIED);
    assert_eq!(
        fs.file("kept.txt"),
        Some(b"keep".to_vec()),
        "nothing changed"
    );
    assert_eq!(
        world.tree(&port, "Closed").map(|_| ()),
        Err(NtStatus::ACCESS_DENIED)
    );
    assert_eq!(
        world.tree(&port, "Elsewhere").map(|_| ()),
        Err(NtStatus::BAD_NETWORK_NAME)
    );
}

#[test]
fn sharing_binds_opens_on_every_connection_of_the_server() {
    let fs = MemoryFs::new(true);
    fs.put("ledger.db", FileKind::Regular, b"0");
    let port = port();
    let mut first = World::signed_in(1, &fs, &port);
    let mut second = World::signed_in(2, &fs, &port);
    let first_tree = first.tree(&port, "Family Photos").expect("connects").id;
    let second_tree = second.tree(&port, "Family Photos").expect("connects").id;
    let exclusive = create(
        "ledger.db",
        Access::READ_DATA.with(Access::WRITE_DATA),
        ShareAccess::from_bits(0),
        Disposition::Open,
    );
    let encode = |enc: &mut tairix_smb::wire::Encoder| exclusive.encode(enc);
    assert_eq!(
        first.call(&port, first_tree, &[single(Command::Create, &encode)])[0].0,
        NtStatus::SUCCESS
    );
    second
        .client
        .send(second_tree, &[single(Command::Create, &encode)])
        .expect("sends");
    settle(&port, &mut [&mut first, &mut second]);
    assert_eq!(
        second.responses()[0].0,
        NtStatus::SHARING_VIOLATION,
        "the first connection's open shares nothing, and caches none it could let go"
    );
}
