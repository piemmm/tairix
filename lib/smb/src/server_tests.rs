//! The server engine driven by this crate's own client: sign-in verified as
//! the kernel verifies it, trees connected as `smbd`'s front connects them,
//! and files served from memory as a session's file program serves them.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::Duration64;

use super::memory::{now, CountingEnv, System, PASSWORD, READ_ONLY_SHARE, SHARE, USER};
use super::{Limits, Names, Request, Server, ServerConfig};
use crate::client::{Client, Event, Mechanism, Request as ClientRequest, Tree};
use crate::connection::{Body, Message, Ticket};
use crate::crypt::NONCE_SEED_LEN;
use crate::file::create::{
    Access, CreateAction, CreateOptions, CreateRequest, CreateResponse, Disposition, OplockLevel,
    ShareAccess,
};
use crate::file::dir::{ListingFlags, QueryDirectoryRequest, QueryDirectoryResponse};
use crate::file::info::{Class, QueryInfoRequest, QueryInfoResponse, StandardInfo};
use crate::file::io::{CloseRequest, ReadRequest, ReadResponse, WriteRequest};
use crate::file::lease::{BreakNotice, Lease, LeaseAck, LeaseState, LeaseVersion};
use crate::file::lock::{LockElement, LockFlags, LockRequest};
use crate::file::name::SharePath;
use crate::file::notify::{
    Action, ChangeNotifyRequest, ChangeNotifyResponse, NotifyFilter, MAX_CHANGES,
};
use crate::file::{FileAttributes, FileId, NO_FILE};
use crate::header::{Address, Command, Flags, Header};
use crate::negotiate::{Capabilities, Cipher, Dialect, Offer};
use crate::ntlm::{NtlmCredential, NtlmInitiator, NtlmInputs};
use crate::rpc::ShareListing as Listing;
use crate::server::op::Noticed;
use crate::status::NtStatus;
use crate::wire::Encoder;
use crate::SmbError;

const HOST: &str = "nas.local";
const SEED: [u8; NONCE_SEED_LEN] = [0x3c; NONCE_SEED_LEN];

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: *b"tairix smb serve",
        floor: Dialect::Smb300,
        names: Names {
            netbios: String::from("NAS"),
            workgroup: String::from("WORKGROUP"),
            dns: String::from(HOST),
            targets: Vec::from([String::from(HOST), String::from("NAS")]),
        },
        max_io: 1 << 20,
        limits: Limits::DEFAULT,
    }
}

struct Rig {
    client: Client,
    server: Server,
    system: System,
    env: CountingEnv,
    /// The session signed in, once one is.
    session: Option<u64>,
}

fn offer() -> Offer {
    Offer {
        floor: Dialect::Smb300,
        client_guid: [0x11; 16],
        salt: [0x22; 32],
        server_name: String::from(HOST),
    }
}

fn mechanism(password: &str, target: &str) -> Mechanism {
    let credential = NtlmCredential::new(USER, "WORKGROUP", password).expect("names fit");
    let inputs = NtlmInputs {
        client_challenge: [0xcc; 8],
        now: now(),
    };
    Mechanism::Ntlm(NtlmInitiator::new(credential, target, inputs).expect("target fits"))
}

impl Rig {
    fn new() -> Self {
        Self {
            client: Client::new(offer()).expect("encodes"),
            server: Server::new(config(), Duration64::from_secs(10)),
            system: System::new(),
            env: CountingEnv(7),
            session: None,
        }
    }

    /// Carry bytes both ways, answering every request, until neither side
    /// has more to say; the server's failure if it closed the connection.
    fn pump(&mut self) -> Result<(), SmbError> {
        loop {
            let to_server = self.client.take_output();
            if !to_server.is_empty() {
                self.server.receive(&to_server, &mut self.env)?;
            }
            self.system.serve(&mut self.server, &mut self.env)?;
            let to_client = self.server.take_output();
            if to_server.is_empty() && to_client.is_empty() {
                return Ok(());
            }
            self.client
                .receive(&to_client)
                .expect("the client reads what the server answers");
        }
    }

    fn events(&mut self) -> Vec<Event> {
        core::iter::from_fn(|| self.client.next_event()).collect()
    }

    fn signed_in() -> Self {
        let mut rig = Self::new();
        rig.pump().expect("negotiates");
        assert_eq!(rig.events(), [Event::Negotiated]);
        rig.client
            .authenticate(mechanism(PASSWORD, "cifs/nas.local"), SEED, None)
            .expect("starts");
        rig.pump().expect("signs in");
        match rig.events()[..] {
            [Event::Established { session_id }] => rig.session = Some(session_id),
            ref other => panic!("a session: {other:?}"),
        }
        rig
    }

    fn tree(&mut self, share: &str) -> Result<Tree, NtStatus> {
        let ticket = self.client.connect_tree(share).expect("asks");
        self.pump().expect("connects");
        match self.events().pop() {
            Some(Event::TreeConnected { ticket: t, tree }) if t == ticket => Ok(tree),
            Some(Event::TreeRefused { ticket: t, status }) if t == ticket => Err(status),
            other => panic!("{other:?}"),
        }
    }

    /// Send `requests` as one compound on `tree`, answered in order.
    fn call(&mut self, tree: u32, requests: &[ClientRequest<'_>]) -> Vec<Message> {
        let tickets = self.client.send(tree, requests).expect("sends");
        self.pump().expect("answered");
        let mut answered: Vec<(Ticket, Message)> = self
            .events()
            .into_iter()
            .map(|event| match event {
                Event::Response { ticket, message } => (ticket, message),
                other => panic!("{other:?}"),
            })
            .collect();
        tickets
            .iter()
            .map(|ticket| {
                let at = answered
                    .iter()
                    .position(|(answering, _)| answering == ticket)
                    .expect("answered");
                answered.remove(at).1
            })
            .collect()
    }

    fn one(&mut self, tree: u32, command: Command, body: Body<'_>) -> Message {
        self.call(tree, &[send(command, body, Flags::NONE)])
            .remove(0)
    }
}

fn send(command: Command, body: Body<'_>, flags: Flags) -> ClientRequest<'_> {
    ClientRequest {
        command,
        body,
        credit_charge: 1,
        flags,
    }
}

fn status(message: &[u8]) -> NtStatus {
    Header::decode(message).expect("a header").status
}

fn path(names: &[&str]) -> SharePath {
    names
        .iter()
        .try_fold(SharePath::root(), |path, name| path.join(name))
        .expect("a path")
}

fn create(names: &[&str], disposition: Disposition, access: Access) -> CreateRequest {
    CreateRequest {
        path: path(names),
        access,
        attributes: FileAttributes::NONE,
        share: ShareAccess::READ.with(ShareAccess::WRITE),
        disposition,
        options: CreateOptions::NON_DIRECTORY_FILE,
        lease: None,
        durable: None,
        maximal_access: true,
        disk_id: true,
    }
}

fn read_write() -> Access {
    Access::READ_DATA
        .with(Access::WRITE_DATA)
        .with(Access::READ_ATTRIBUTES)
        .with(Access::WRITE_ATTRIBUTES)
        .with(Access::READ_CONTROL)
        .with(Access::DELETE)
}

fn opened(message: &[u8]) -> CreateResponse {
    assert_eq!(status(message), NtStatus::SUCCESS, "the create");
    CreateResponse::decode(message).expect("a create response")
}

#[test]
fn a_client_signs_in_on_311_and_every_message_after_is_sealed() {
    let mut rig = Rig::signed_in();
    let negotiated = rig.client.negotiated().expect("negotiated");
    assert_eq!(negotiated.dialect, Dialect::Smb311);
    assert_eq!(negotiated.cipher, Cipher::Aes256Gcm);
    let tree = rig.tree(SHARE).expect("connects");
    assert_eq!(tree.share.maximal_access, 0x001f_01ff);
    // A sealed frame begins with the transform's protocol id.
    let request = create(&["x"], Disposition::OpenIf, read_write());
    rig.client
        .send(
            tree.id,
            &[send(
                Command::Create,
                &|enc| request.encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    let frame = rig.client.take_output();
    assert_eq!(frame[4..8], crate::crypt::TRANSFORM_PROTOCOL_ID);
    rig.server.receive(&frame, &mut rig.env).expect("takes it");
    rig.system
        .serve(&mut rig.server, &mut rig.env)
        .expect("answers");
    let answer = rig.server.take_output();
    assert_eq!(answer[4..8], crate::crypt::TRANSFORM_PROTOCOL_ID);
}

#[test]
fn a_wrong_password_is_refused_and_repeated_failures_end_the_connection() {
    let mut rig = Rig::new();
    rig.pump().expect("negotiates");
    rig.events();
    for attempt in 0..=Limits::DEFAULT.failed_sign_ins {
        rig.client
            .authenticate(mechanism("wrong", "cifs/nas.local"), SEED, None)
            .expect("starts");
        let outcome = rig.pump();
        if attempt < Limits::DEFAULT.failed_sign_ins {
            outcome.expect("refused, not dropped");
            assert_eq!(rig.events(), [Event::Rejected(NtStatus::LOGON_FAILURE)]);
        } else {
            assert_eq!(outcome, Err(SmbError::Status(NtStatus::LOGON_FAILURE)));
            assert!(rig.server.is_closed());
        }
    }
}

#[test]
fn a_sign_in_bound_to_another_server_is_refused_as_relayed() {
    let mut rig = Rig::new();
    rig.pump().expect("negotiates");
    rig.events();
    rig.client
        .authenticate(mechanism(PASSWORD, "cifs/elsewhere"), SEED, None)
        .expect("starts");
    rig.pump().expect("refused");
    assert_eq!(rig.events(), [Event::Rejected(NtStatus::LOGON_FAILURE)]);
}

#[test]
fn a_file_written_through_a_share_reads_back_and_lands_in_it() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    let request = create(&["notes.txt"], Disposition::Create, read_write());
    let response = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc)));
    assert_eq!(response.action, CreateAction::Created);
    assert!(response.maximal_access.is_some() && response.disk_id.is_some());
    let file = response.file_id;
    let write = WriteRequest {
        offset: 0,
        file_id: file,
        write_through: false,
        data: b"hello, world",
    };
    let written = rig.one(tree, Command::Write, &|enc| write.encode(enc));
    assert_eq!(status(&written), NtStatus::SUCCESS);
    let read = ReadRequest::new(file, 7, 64);
    let message = rig.one(tree, Command::Read, &|enc| read.encode(enc));
    assert_eq!(status(&message), NtStatus::SUCCESS);
    assert_eq!(ReadResponse::decode(&message).expect("data").data, b"world");
    let past = ReadRequest::new(file, 100, 4);
    let message = rig.one(tree, Command::Read, &|enc| past.encode(enc));
    assert_eq!(status(&message), NtStatus::END_OF_FILE);
    let close = CloseRequest {
        post_query: true,
        file_id: file,
    };
    let message = rig.one(tree, Command::Close, &|enc| close.encode(enc));
    assert_eq!(status(&message), NtStatus::SUCCESS);
    assert_eq!(
        rig.system.share.file("notes.txt"),
        Some(&b"hello, world"[..])
    );
    // The open is gone: its FileId names nothing now.
    let message = rig.one(tree, Command::Read, &|enc| read.encode(enc));
    assert_eq!(status(&message), NtStatus::FILE_CLOSED);
}

#[test]
fn a_read_only_share_refuses_every_change() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(READ_ONLY_SHARE).expect("connects");
    assert_eq!(tree.share.maximal_access, 0x0012_00a9);
    for (disposition, access) in [
        (Disposition::Create, Access::READ_DATA),
        (Disposition::Open, Access::WRITE_DATA),
        (Disposition::Open, Access::DELETE),
        (Disposition::OverwriteIf, Access::READ_DATA),
    ] {
        let request = create(&["photo.jpg"], disposition, access);
        let message = rig.one(tree.id, Command::Create, &|enc| request.encode(enc));
        assert_eq!(status(&message), NtStatus::ACCESS_DENIED, "{disposition:?}");
    }
    rig.system.share.put("photo.jpg", b"jpeg");
    let request = CreateRequest {
        access: Access::from_bits(0x0200_0000),
        ..create(&["photo.jpg"], Disposition::Open, Access::NONE)
    };
    let response = opened(&rig.one(tree.id, Command::Create, &|enc| request.encode(enc)));
    let maximal = response.maximal_access.expect("asked").access;
    assert_eq!(maximal.bits() & 0x0001_0156, 0, "nothing that changes it");
}

#[test]
fn an_unknown_share_and_the_administrative_ones_are_refused() {
    let mut rig = Rig::signed_in();
    assert_eq!(
        rig.tree("missing").map(|tree| tree.id),
        Err(NtStatus::BAD_NETWORK_NAME)
    );
    assert_eq!(
        rig.tree("C$").map(|tree| tree.id),
        Err(NtStatus::BAD_NETWORK_NAME)
    );
    assert!(rig.tree("family photos").is_ok());
}

#[test]
fn the_share_listing_names_the_shares_the_account_reaches() {
    let mut rig = Rig::signed_in();
    let ipc = rig.tree("IPC$").expect("connects").id;
    let mut listing = Listing::new(r"\\nas.local", false).expect("a listing");
    while let Some(command) = listing.command() {
        let message = rig.one(ipc, command, &|enc| listing.encode(enc));
        listing.answer(&message);
    }
    let list = listing.finish().expect("listed");
    let names: Vec<&str> = list
        .shares
        .iter()
        .map(|share| share.name.as_str())
        .collect();
    assert_eq!(names, ["Family Photos"]);
    assert_eq!(list.shares[0].remark, "Pictures");
}

#[test]
fn a_listing_matches_its_pattern_and_ends() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    for name in ["a.txt", "b.txt", "c.jpg"] {
        rig.system.share.put(name, b"x");
    }
    let request = CreateRequest {
        options: CreateOptions::DIRECTORY_FILE,
        ..create(
            &[],
            Disposition::Open,
            Access::READ_DATA.with(Access::READ_ATTRIBUTES),
        )
    };
    let directory = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc))).file_id;
    let mut query =
        QueryDirectoryRequest::everything(ListingFlags::RESTART_SCANS, directory, 65_536);
    query.pattern = String::from("*.txt");
    let message = rig.one(tree, Command::QueryDirectory, &|enc| query.encode(enc));
    assert_eq!(status(&message), NtStatus::SUCCESS);
    let response = QueryDirectoryResponse::decode(&message).expect("a listing");
    let names: Vec<String> = response
        .entries()
        .map(|entry| entry.expect("an entry").name().expect("a name"))
        .collect();
    assert_eq!(names, ["a.txt", "b.txt"]);
    query.flags = ListingFlags::NONE;
    let message = rig.one(tree, Command::QueryDirectory, &|enc| query.encode(enc));
    assert_eq!(status(&message), NtStatus::NO_MORE_FILES);
    query.flags = ListingFlags::RESTART_SCANS;
    query.pattern = String::from("*.png");
    let message = rig.one(tree, Command::QueryDirectory, &|enc| query.encode(enc));
    assert_eq!(status(&message), NtStatus::NO_SUCH_FILE);
    query.pattern = String::from("a\\b");
    let message = rig.one(tree, Command::QueryDirectory, &|enc| query.encode(enc));
    assert_eq!(status(&message), NtStatus::OBJECT_NAME_INVALID);
}

#[test]
fn a_related_compound_uses_the_open_its_create_made() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("report.pdf", b"%PDF");
    let request = create(&["report.pdf"], Disposition::Open, read_write());
    let query = QueryInfoRequest {
        class: Class::Standard,
        output_length: 24,
        file_id: NO_FILE,
        additional: 0,
    };
    let close = CloseRequest {
        post_query: false,
        file_id: NO_FILE,
    };
    let answers = rig.call(
        tree,
        &[
            send(Command::Create, &|enc| request.encode(enc), Flags::NONE),
            send(
                Command::QueryInfo,
                &|enc| query.encode(enc),
                Flags::RELATED_OPERATIONS,
            ),
            send(
                Command::Close,
                &|enc| close.encode(enc),
                Flags::RELATED_OPERATIONS,
            ),
        ],
    );
    assert_eq!(
        answers.iter().map(|m| status(m)).collect::<Vec<_>>(),
        [NtStatus::SUCCESS; 3]
    );
    let standard =
        StandardInfo::decode(QueryInfoResponse::decode(&answers[1]).expect("info").output)
            .expect("standard");
    assert_eq!(standard.end_of_file, 4);
    assert_eq!(
        rig.system.share.open_count(),
        0,
        "the compound closed what it opened"
    );

    // A failed create fails what inherits from it with its status.
    let missing = create(&["missing"], Disposition::Open, read_write());
    let answers = rig.call(
        tree,
        &[
            send(Command::Create, &|enc| missing.encode(enc), Flags::NONE),
            send(
                Command::Close,
                &|enc| close.encode(enc),
                Flags::RELATED_OPERATIONS,
            ),
        ],
    );
    assert_eq!(
        answers.iter().map(|m| status(m)).collect::<Vec<_>>(),
        [NtStatus::OBJECT_NAME_NOT_FOUND; 2]
    );
}

#[test]
fn a_second_open_is_refused_where_sharing_excludes_it() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("report", b"draft");
    let first = create(&["report"], Disposition::Open, read_write());
    opened(&rig.one(tree, Command::Create, &|enc| first.encode(enc)));
    let deleting = create(&["report"], Disposition::Open, read_write());
    assert_eq!(
        status(&rig.one(tree, Command::Create, &|enc| deleting.encode(enc))),
        NtStatus::SHARING_VIOLATION,
        "the first shares no deletion"
    );
    let overwrite = CreateRequest {
        share: ShareAccess::READ,
        ..create(&["report"], Disposition::OverwriteIf, read_write())
    };
    assert_eq!(
        status(&rig.one(tree, Command::Create, &|enc| overwrite.encode(enc))),
        NtStatus::SHARING_VIOLATION
    );
    assert_eq!(
        rig.system.share.file("report"),
        Some(&b"draft"[..]),
        "a refused overwrite truncated nothing"
    );
    let reader = CreateRequest {
        share: ShareAccess::READ
            .with(ShareAccess::WRITE)
            .with(ShareAccess::DELETE),
        ..create(&["report"], Disposition::Open, Access::READ_DATA)
    };
    opened(&rig.one(tree, Command::Create, &|enc| reader.encode(enc)));
}

#[test]
fn a_blocking_lock_is_answered_pending_then_granted_or_cancelled() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("db", b"0123456789");
    let open = |rig: &mut Rig| -> FileId {
        let access = Access::READ_DATA.with(Access::WRITE_DATA);
        let request = create(&["db"], Disposition::Open, access);
        opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc))).file_id
    };
    let (first, second) = (open(&mut rig), open(&mut rig));
    let lock = |file: FileId, flags: LockFlags| LockRequest {
        sequence: 0,
        file_id: file,
        elements: Vec::from([LockElement {
            offset: 0,
            length: 4,
            flags,
        }]),
    };
    let exclusive = LockFlags::EXCLUSIVE.with(LockFlags::FAIL_IMMEDIATELY);
    let held = lock(first, exclusive);
    assert_eq!(
        status(&rig.one(tree, Command::Lock, &|enc| held.encode(enc))),
        NtStatus::SUCCESS
    );
    let refused = lock(second, exclusive);
    assert_eq!(
        status(&rig.one(tree, Command::Lock, &|enc| refused.encode(enc))),
        NtStatus::LOCK_NOT_GRANTED
    );
    // A waiting lock: the client sees only the final answer, once the first
    // unlocks.
    let waits = lock(second, LockFlags::EXCLUSIVE);
    let tickets = rig
        .client
        .send(
            tree,
            &[send(Command::Lock, &|enc| waits.encode(enc), Flags::NONE)],
        )
        .expect("sends");
    rig.pump().expect("pending");
    assert!(rig.events().is_empty(), "still waiting");
    assert_eq!(rig.system.waiting.len(), 1);
    let unlock = lock(first, LockFlags::UNLOCK);
    let answers = {
        let tickets_unlock = rig
            .client
            .send(
                tree,
                &[send(Command::Lock, &|enc| unlock.encode(enc), Flags::NONE)],
            )
            .expect("sends");
        rig.pump().expect("answered");
        let events = rig.events();
        assert_eq!(events.len(), 2, "{events:?}");
        (tickets_unlock, events)
    };
    let granted = answers.1.iter().find_map(|event| match event {
        Event::Response { ticket, message } if *ticket == tickets[0] => Some(status(message)),
        _ => None,
    });
    assert_eq!(granted, Some(NtStatus::SUCCESS));

    // Cancelled while it waits.
    let again = lock(first, LockFlags::EXCLUSIVE);
    let tickets = rig
        .client
        .send(
            tree,
            &[send(Command::Lock, &|enc| again.encode(enc), Flags::NONE)],
        )
        .expect("sends");
    rig.pump().expect("pending");
    rig.client.cancel(tickets[0]).expect("cancels");
    rig.pump().expect("cancelled");
    match &rig.events()[..] {
        [Event::Response { ticket, message }] if *ticket == tickets[0] => {
            assert_eq!(status(message), NtStatus::CANCELLED);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_revoked_tree_answers_as_deleted_and_logoff_ends_the_session() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("a", b"a");
    let request = create(&["a"], Disposition::Open, read_write());
    opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc)));
    let session = rig.server.sessions[0].id;
    rig.server.revoke(session, "family photos");
    rig.system
        .serve(&mut rig.server, &mut rig.env)
        .expect("served");
    assert_eq!(rig.system.closed_trees, [tree]);
    let message = rig.one(tree, Command::Create, &|enc| request.encode(enc));
    assert_eq!(status(&message), NtStatus::NETWORK_NAME_DELETED);
    rig.client.logoff().expect("asks");
    rig.pump().expect("logs off");
    assert_eq!(rig.events(), [Event::LoggedOff]);
    assert_eq!(rig.system.closed_sessions, [session]);
}

#[test]
fn a_security_descriptor_is_too_small_first_then_whole() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("s", b"");
    let request = create(&["s"], Disposition::Open, read_write());
    let file = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc))).file_id;
    let query = |length: u32| QueryInfoRequest {
        class: Class::Other(3, 0),
        output_length: length,
        file_id: file,
        additional: 0x7,
    };
    let small = query(8);
    let message = rig.one(tree, Command::QueryInfo, &|enc| small.encode(enc));
    assert_eq!(status(&message), NtStatus::BUFFER_TOO_SMALL);
    let whole = query(4096);
    let message = rig.one(tree, Command::QueryInfo, &|enc| whole.encode(enc));
    assert_eq!(status(&message), NtStatus::SUCCESS);
    let descriptor = QueryInfoResponse::decode(&message)
        .expect("output")
        .output
        .to_vec();
    assert_eq!(
        descriptor[..4],
        [1, 0, 0x04, 0x80],
        "revision 1, self-relative with a DACL"
    );
    let sacl = QueryInfoRequest {
        additional: 0x8,
        ..query(4096)
    };
    let message = rig.one(tree, Command::QueryInfo, &|enc| sacl.encode(enc));
    assert_eq!(status(&message), NtStatus::ACCESS_DENIED);
}

#[test]
fn a_client_that_does_not_sign_in_in_time_is_dropped() {
    let mut server = Server::new(config(), Duration64::from_secs(10));
    assert_eq!(server.deadline(), Some(Duration64::from_secs(40)));
    server
        .tick(Duration64::from_secs(39))
        .expect("within the grace");
    assert_eq!(
        server.tick(Duration64::from_secs(40)),
        Err(SmbError::Protocol)
    );
    assert!(server.is_closed());
}

#[test]
fn an_smb1_frame_or_a_replayed_message_ends_the_connection() {
    let mut server = Server::new(config(), Duration64::from_secs(0));
    let smb1 = [0, 0, 0, 8, 0xff, b'S', b'M', b'B', 0x72, 0, 0, 0];
    assert_eq!(
        server.receive(&smb1, &mut CountingEnv(1)),
        Err(SmbError::Protocol)
    );
    assert!(server.is_closed());

    let mut rig = Rig::signed_in();
    rig.client.echo().expect("asks");
    let frame = rig.client.take_output();
    rig.server
        .receive(&frame, &mut rig.env)
        .expect("answered once");
    assert_eq!(
        rig.server.receive(&frame, &mut rig.env),
        Err(SmbError::NoCredit),
        "a message id is used once"
    );
}

#[test]
fn an_unsealed_request_on_a_signed_in_session_ends_the_connection() {
    let mut rig = Rig::signed_in();
    let session = rig.server.sessions[0].id;
    let mut enc = Encoder::new();
    Header {
        credit_charge: 1,
        status: NtStatus::SUCCESS,
        command: Command::Echo,
        credits: 1,
        flags: Flags::NONE,
        next_command: 0,
        message_id: 3,
        address: crate::header::Address::Sync { tree_id: 0 },
        session_id: session,
        signature: [0; 16],
    }
    .encode(&mut enc);
    crate::simple::encode_empty(&mut enc);
    let message = enc.finish().expect("encodes");
    let mut frame = crate::frame::prefix(message.len()).expect("fits").to_vec();
    frame.extend_from_slice(&message);
    assert_eq!(
        rig.server.receive(&frame, &mut rig.env),
        Err(SmbError::Integrity)
    );
    assert!(rig.server.is_closed());
    assert_eq!(
        rig.server.next_request(),
        Some(Request::SessionClosed { session }),
        "the session's program is told it ended"
    );
}

#[test]
fn a_read_only_trees_open_or_create_never_asks_to_create() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(READ_ONLY_SHARE).expect("connects").id;
    let reading = Access::READ_DATA.with(Access::READ_ATTRIBUTES);
    let missing = create(&["new.txt"], Disposition::OpenIf, reading);
    let message = rig.one(tree, Command::Create, &|enc| missing.encode(enc));
    assert_eq!(status(&message), NtStatus::ACCESS_DENIED);
    assert_eq!(rig.system.share.file("new.txt"), None, "nothing was made");
    let absent = create(&["new.txt"], Disposition::Open, reading);
    let message = rig.one(tree, Command::Create, &|enc| absent.encode(enc));
    assert_eq!(status(&message), NtStatus::OBJECT_NAME_NOT_FOUND);
    rig.system.share.put("old.txt", b"kept");
    let existing = create(&["old.txt"], Disposition::OpenIf, reading);
    let response = opened(&rig.one(tree, Command::Create, &|enc| existing.encode(enc)));
    assert_eq!(response.action, CreateAction::Opened);
}

#[test]
fn a_read_or_write_reaching_past_any_files_end_is_refused() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    let request = create(
        &["big"],
        Disposition::OpenIf,
        read_write().with(Access::APPEND_DATA),
    );
    let file = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc))).file_id;
    let far = i64::MAX as u64 - 2;
    let write = WriteRequest {
        offset: far,
        file_id: file,
        write_through: false,
        data: b"four",
    };
    let message = rig.one(tree, Command::Write, &|enc| write.encode(enc));
    assert_eq!(status(&message), NtStatus::INVALID_PARAMETER);
    let read = ReadRequest::new(file, u64::MAX - 1, 16);
    let message = rig.one(tree, Command::Read, &|enc| read.encode(enc));
    assert_eq!(status(&message), NtStatus::INVALID_PARAMETER);
    let appended = WriteRequest {
        offset: u64::MAX,
        ..write
    };
    let message = rig.one(tree, Command::Write, &|enc| appended.encode(enc));
    assert_eq!(
        status(&message),
        NtStatus::SUCCESS,
        "the end-of-file marker still appends"
    );
    assert_eq!(rig.system.share.file("big"), Some(&b"four"[..]));
}

/// Regression: a size no file reaches went to the file program, and the test
/// system's share grew a file to whatever it was asked, aborting the process.
#[test]
fn a_size_past_any_files_end_is_refused_and_a_file_past_the_room_is_full() {
    use super::files::{FSCTL_SRV_COPYCHUNK_WRITE, FSCTL_SRV_REQUEST_RESUME_KEY};
    use super::memory::ROOM;
    use crate::file::info::SetInfoRequest;
    use crate::ioctl::{IoctlRequest, IoctlResponse, IS_FSCTL};
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    let open = |rig: &mut Rig, name| {
        let request = create(&[name], Disposition::OpenIf, read_write());
        opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc))).file_id
    };
    let big = open(&mut rig, "big");
    let set = |rig: &mut Rig, class: Class, size: u64| {
        let request = SetInfoRequest::new(class, big, |enc| enc.u64(size)).expect("encodes");
        status(&rig.one(tree, Command::SetInfo, &|enc| request.encode(enc)))
    };
    let furthest = i64::MAX as u64;
    for size in [furthest + 1, u64::MAX] {
        assert_eq!(
            set(&mut rig, Class::EndOfFile, size),
            NtStatus::INVALID_PARAMETER
        );
        assert_eq!(
            set(&mut rig, Class::Other(1, 19), size),
            NtStatus::INVALID_PARAMETER,
            "an allocation"
        );
    }
    assert_eq!(
        set(&mut rig, Class::EndOfFile, furthest),
        NtStatus::DISK_FULL
    );
    assert_eq!(
        set(&mut rig, Class::EndOfFile, ROOM + 1),
        NtStatus::DISK_FULL
    );
    assert_eq!(set(&mut rig, Class::EndOfFile, ROOM), NtStatus::SUCCESS);
    assert_eq!(
        rig.system.share.file("big").map(<[u8]>::len),
        usize::try_from(ROOM).ok()
    );
    assert_eq!(set(&mut rig, Class::EndOfFile, 4), NtStatus::SUCCESS);

    let write = WriteRequest {
        offset: furthest - 4,
        file_id: big,
        write_through: false,
        data: b"four",
    };
    let message = rig.one(tree, Command::Write, &|enc| write.encode(enc));
    assert_eq!(status(&message), NtStatus::DISK_FULL);

    let resume = IoctlRequest {
        ctl_code: FSCTL_SRV_REQUEST_RESUME_KEY,
        file_id: big,
        input: Vec::new(),
        max_output_response: 32,
        flags: IS_FSCTL,
    };
    let message = rig.one(tree, Command::Ioctl, &|enc| resume.encode(enc));
    let key = IoctlResponse::decode(&message).expect("a key").output;
    let far = open(&mut rig, "far");
    let mut chunks = Encoder::new();
    chunks.bytes(&key[..24]);
    chunks.u32(1);
    chunks.u32(0);
    chunks.u64(0);
    chunks.u64(furthest - 4);
    chunks.u32(4);
    chunks.u32(0);
    let copy = IoctlRequest {
        ctl_code: FSCTL_SRV_COPYCHUNK_WRITE,
        file_id: far,
        input: chunks.finish().expect("encodes"),
        max_output_response: 12,
        flags: IS_FSCTL,
    };
    let message = rig.one(tree, Command::Ioctl, &|enc| copy.encode(enc));
    assert_eq!(status(&message), NtStatus::DISK_FULL);
    assert_eq!(rig.system.share.file("big"), Some(&[0u8; 4][..]));
    assert_eq!(rig.system.share.file("far"), Some(&b""[..]));
}

/// A client spoken by hand, one unsealed message at a time until it holds
/// keys, for what the crate's client never sends.
struct Raw {
    server: Server,
    system: System,
    env: CountingEnv,
    next_id: u64,
    session: u64,
    keys: Option<crate::crypt::SessionKeys>,
}

impl Raw {
    fn new(config: ServerConfig) -> Self {
        Self {
            server: Server::new(config, Duration64::from_secs(0)),
            system: System::new(),
            env: CountingEnv(3),
            next_id: 0,
            session: 0,
            keys: None,
        }
    }

    /// Send one request, sealed once keys are held, answering what it asks;
    /// its one response.
    fn send(&mut self, command: Command, tree: u32, body: impl FnOnce(&mut Encoder)) -> Vec<u8> {
        let bytes = self.frame(command, tree, body);
        self.server.receive(&bytes, &mut self.env).expect("taken");
        self.system
            .serve(&mut self.server, &mut self.env)
            .expect("served");
        let output = self.server.take_output();
        self.response(output)
    }

    /// One request's frame, sealed once keys are held.
    fn frame(&mut self, command: Command, tree: u32, body: impl FnOnce(&mut Encoder)) -> Vec<u8> {
        let mut enc = Encoder::new();
        Header {
            credit_charge: 1,
            status: NtStatus::SUCCESS,
            command,
            credits: 8,
            flags: Flags::NONE,
            next_command: 0,
            message_id: self.next_id,
            address: crate::header::Address::Sync { tree_id: tree },
            session_id: self.session,
            signature: [0; 16],
        }
        .encode(&mut enc);
        body(&mut enc);
        let message = enc.finish().expect("encodes");
        self.next_id += 1;
        let frame = match &mut self.keys {
            Some(keys) => {
                let mut frame = alloc::vec![0; crate::crypt::TRANSFORM_HEADER_LEN];
                frame.extend_from_slice(&message);
                keys.seal(self.session, &mut frame).expect("seals");
                frame
            }
            None => message,
        };
        let mut bytes = crate::frame::prefix(frame.len()).expect("fits").to_vec();
        bytes.extend_from_slice(&frame);
        bytes
    }

    /// The one response `output` frames, opened once keys are held.
    fn response(&self, mut output: Vec<u8>) -> Vec<u8> {
        let mut response = output.split_off(crate::frame::PREFIX_LEN);
        if let Some(keys) = &self.keys {
            if response[..4] == crate::crypt::TRANSFORM_PROTOCOL_ID {
                return keys.open(&mut response).expect("opens").to_vec();
            }
        }
        response
    }
}

fn negotiate_request(dialects: &[Dialect], encryption: bool) -> crate::negotiate::NegotiateRequest {
    let mut request = offer().request();
    request.dialects = dialects.iter().map(|d| d.code()).collect();
    if !dialects.contains(&Dialect::Smb311) {
        request.contexts.clear();
    }
    if !encryption {
        request.capabilities = request
            .capabilities
            .without(crate::negotiate::Capabilities::ENCRYPTION);
    }
    request
}

#[test]
fn negotiation_takes_the_highest_dialect_offered_and_refuses_what_cannot_seal() {
    use crate::negotiate::{Capabilities, NegotiateResponse};
    let answer = |config: ServerConfig, request: crate::negotiate::NegotiateRequest| {
        let mut raw = Raw::new(config);
        let message = raw.send(Command::Negotiate, 0, |enc| request.encode(enc));
        (status(&message), NegotiateResponse::decode(&message).ok())
    };
    let (ok, response) = answer(
        config(),
        negotiate_request(&[Dialect::Smb300, Dialect::Smb302], true),
    );
    assert_eq!(ok, NtStatus::SUCCESS);
    let response = response.expect("a response");
    assert_eq!(response.dialect, Dialect::Smb302.code());
    assert!(response.capabilities.contains(Capabilities::ENCRYPTION));
    for request in [
        negotiate_request(&[Dialect::Smb300], false),
        crate::negotiate::NegotiateRequest {
            dialects: Vec::from([0x0202, 0x0210]),
            ..negotiate_request(&[Dialect::Smb300], true)
        },
    ] {
        assert_eq!(answer(config(), request).0, NtStatus::NOT_SUPPORTED);
    }
    let floor = ServerConfig {
        floor: Dialect::Smb311,
        ..config()
    };
    assert_eq!(
        answer(
            floor,
            negotiate_request(&[Dialect::Smb300, Dialect::Smb302], true)
        )
        .0,
        NtStatus::NOT_SUPPORTED
    );
    let mut bare = negotiate_request(&[Dialect::Smb311], true);
    bare.contexts.clear();
    assert_eq!(answer(config(), bare).0, NtStatus::INVALID_PARAMETER);
}

/// Sign in by hand over `raw`, wrapping the NTLM tokens in SPNEGO listing
/// `mechanisms` — NTLMSSP first, or after another — or sending them raw.
fn sign_in_by_hand(raw: &mut Raw, mechanisms: Option<&[&[u8]]>) -> NtStatus {
    signed_in_by_hand(raw, mechanisms).0
}

/// As [`sign_in_by_hand`], with the session key the client holds after.
fn signed_in_by_hand(raw: &mut Raw, mechanisms: Option<&[&[u8]]>) -> (NtStatus, Option<[u8; 16]>) {
    use crate::session::{SessionSetupRequest, SessionSetupResponse};
    use crate::spnego::{NegState, Reply};
    let credential = NtlmCredential::new(USER, "WORKGROUP", PASSWORD).expect("fits");
    let mut initiator = NtlmInitiator::new(
        credential,
        "cifs/nas.local",
        NtlmInputs {
            client_challenge: [0xcc; 8],
            now: now(),
        },
    )
    .expect("fits");
    let negotiate = initiator.negotiate().expect("encodes");
    let setup = |buffer: Vec<u8>| SessionSetupRequest {
        binding: false,
        security_mode: crate::negotiate::SecurityMode::SIGNING_ENABLED,
        capabilities: crate::negotiate::Capabilities::NONE,
        previous_session_id: 0,
        security_buffer: buffer,
    };
    let mut mech_types = Vec::new();
    let first = match mechanisms {
        None => negotiate.clone(),
        Some(mechanisms) => {
            let mut w = tairix_der::Writer::new();
            w.sequence(|w| mechanisms.iter().for_each(|m| w.oid(m)));
            mech_types = w.finish().expect("encodes");
            let mut w = tairix_der::Writer::new();
            w.constructed(tairix_der::Tag::application(0), |w| {
                w.oid(crate::spnego::OID);
                w.explicit(0, |w| {
                    w.sequence(|w| {
                        w.explicit(0, |w| {
                            w.sequence(|w| mechanisms.iter().for_each(|m| w.oid(m)));
                        });
                        if mechanisms[0] == crate::ntlm::OID {
                            w.explicit(2, |w| w.octet_string(&negotiate));
                        }
                    });
                });
            });
            w.finish().expect("encodes")
        }
    };
    let request = setup(first);
    let mut message = raw.send(Command::SessionSetup, 0, |enc| request.encode(enc));
    raw.session = Header::decode(&message).expect("a header").session_id;
    if status(&message) != NtStatus::MORE_PROCESSING_REQUIRED {
        return (status(&message), None);
    }
    if mechanisms.is_some_and(|m| m[0] != crate::ntlm::OID) {
        // Told NTLMSSP, its first token is sent now.
        let buffer = SessionSetupResponse::decode(&message)
            .expect("setup")
            .security_buffer;
        let told = Reply::decode(&buffer).expect("a reply");
        assert_eq!(
            (told.state, told.mechanism, told.token),
            (
                Some(NegState::AcceptIncomplete),
                Some(crate::ntlm::OID),
                None
            )
        );
        let request = setup(crate::spnego::response(&negotiate, &[]).expect("encodes"));
        message = raw.send(Command::SessionSetup, 0, |enc| request.encode(enc));
    }
    assert_eq!(status(&message), NtStatus::MORE_PROCESSING_REQUIRED);
    let buffer = SessionSetupResponse::decode(&message)
        .expect("setup")
        .security_buffer;
    let challenge = if mechanisms.is_none() {
        buffer
    } else {
        Reply::decode(&buffer)
            .expect("a reply")
            .token
            .expect("a challenge")
            .to_vec()
    };
    let authenticate = initiator.authenticate(&challenge).expect("authenticates");
    let last = if mechanisms.is_none() {
        authenticate
    } else {
        let mic = initiator.sign(&mech_types).expect("signs");
        crate::spnego::response(&authenticate, &mic).expect("encodes")
    };
    let request = setup(last);
    let message = raw.send(Command::SessionSetup, 0, |enc| request.encode(enc));
    (status(&message), initiator.session_key().copied())
}

#[test]
fn a_sign_in_leg_arriving_while_another_is_answered_is_not_accepted() {
    use crate::session::{SessionSetupRequest, SessionSetupResponse};
    let setup = |buffer: Vec<u8>| SessionSetupRequest {
        binding: false,
        security_mode: crate::negotiate::SecurityMode::SIGNING_ENABLED,
        capabilities: crate::negotiate::Capabilities::NONE,
        previous_session_id: 0,
        security_buffer: buffer,
    };
    let mut raw = Raw::new(config());
    let request = negotiate_request(&[Dialect::Smb302], true);
    raw.send(Command::Negotiate, 0, |enc| request.encode(enc));
    let credential = NtlmCredential::new(USER, "WORKGROUP", PASSWORD).expect("fits");
    let inputs = NtlmInputs {
        client_challenge: [0xcc; 8],
        now: now(),
    };
    let mut initiator = NtlmInitiator::new(credential, "cifs/nas.local", inputs).expect("fits");
    let negotiate = initiator.negotiate().expect("encodes");
    let first = setup(negotiate.clone());
    let message = raw.send(Command::SessionSetup, 0, |enc| first.encode(enc));
    raw.session = Header::decode(&message).expect("a header").session_id;
    let challenge = SessionSetupResponse::decode(&message)
        .expect("setup")
        .security_buffer;
    assert_eq!(raw.system.challenges.len(), 1, "the system issued it");
    let authenticate = setup(initiator.authenticate(&challenge).expect("authenticates"));
    let bytes = raw.frame(Command::SessionSetup, 0, |enc| authenticate.encode(enc));
    raw.server.receive(&bytes, &mut raw.env).expect("taken");
    let Some(Request::Verify { token, sign_in, .. }) = raw.server.next_request() else {
        panic!("a verification");
    };
    assert!(raw.server.take_output().is_empty(), "the leg waits");
    let again = setup(negotiate);
    let bytes = raw.frame(Command::SessionSetup, 0, |enc| again.encode(enc));
    raw.server.receive(&bytes, &mut raw.env).expect("taken");
    let output = raw.server.take_output();
    assert_eq!(
        status(&raw.response(output)),
        NtStatus::REQUEST_NOT_ACCEPTED
    );
    let verified = raw.system.verify(&sign_in);
    assert!(
        raw.system.challenges.is_empty(),
        "a challenge verifies once"
    );
    raw.server
        .answer(token, super::Answer::Verified(verified), &mut raw.env)
        .expect("answered");
    let output = raw.server.take_output();
    assert_eq!(status(&raw.response(output)), NtStatus::SUCCESS);
    assert_eq!(
        raw.system.verify(&sign_in).map(|verified| verified.uid),
        Err(NtStatus::LOGON_FAILURE),
        "nor again"
    );
}

#[test]
fn ntlm_offered_after_another_mechanism_or_raw_still_signs_in() {
    const NEGOEX: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x1e];
    for mechanisms in [
        Some(&[NEGOEX, crate::ntlm::OID][..]),
        Some(&[crate::ntlm::OID][..]),
        None,
    ] {
        let mut raw = Raw::new(config());
        let request = negotiate_request(&[Dialect::Smb302], true);
        raw.send(Command::Negotiate, 0, |enc| request.encode(enc));
        assert_eq!(
            sign_in_by_hand(&mut raw, mechanisms),
            NtStatus::SUCCESS,
            "{mechanisms:?}"
        );
    }
    let mut raw = Raw::new(config());
    let request = negotiate_request(&[Dialect::Smb302], true);
    raw.send(Command::Negotiate, 0, |enc| request.encode(enc));
    assert_eq!(
        sign_in_by_hand(&mut raw, Some(&[NEGOEX])),
        NtStatus::LOGON_FAILURE,
        "a client offering no NTLMSSP is refused"
    );
}

#[test]
fn a_302_session_seals_under_ccm_and_validates_its_negotiation() {
    use crate::crypt::{KeyInputs, PreauthHash, SessionKeys};
    use crate::ioctl::{IoctlRequest, IoctlResponse};
    use crate::negotiate::{
        validate_negotiate_input, validate_negotiate_output, Cipher, NegotiateResponse,
        SigningAlgorithm, FSCTL_VALIDATE_NEGOTIATE_INFO,
    };
    use crate::tree::{TreeConnectRequest, TreeConnectResponse};
    let mut raw = Raw::new(config());
    let negotiate = negotiate_request(&[Dialect::Smb300, Dialect::Smb302], true);
    let answer = raw.send(Command::Negotiate, 0, |enc| negotiate.encode(enc));
    let response = NegotiateResponse::decode(&answer).expect("negotiated");
    let (signed_in, key) = signed_in_by_hand(&mut raw, Some(&[crate::ntlm::OID][..]));
    assert_eq!(signed_in, NtStatus::SUCCESS);
    let key = key.expect("a session key");
    raw.keys = Some(
        SessionKeys::derive(
            &KeyInputs {
                dialect: Dialect::Smb302,
                cipher: Cipher::Aes128Ccm,
                signing: SigningAlgorithm::AesCmac,
                session_key: &key,
                preauth: &PreauthHash::new(),
            },
            crate::Role::Client,
            &SEED,
        )
        .expect("derives"),
    );
    let connect = TreeConnectRequest {
        path: String::from(r"\\nas.local\Family Photos"),
    };
    let message = raw.send(Command::TreeConnect, 0, |enc| connect.encode(enc));
    assert_eq!(
        status(&message),
        NtStatus::SUCCESS,
        "sealed under AES-128-CCM"
    );
    TreeConnectResponse::decode(&message).expect("a tree");
    let tree = match Header::decode(&message).expect("a header").address {
        crate::header::Address::Sync { tree_id } => tree_id,
        crate::header::Address::Async { .. } => panic!("a tree is named synchronously"),
    };
    let validate = IoctlRequest {
        ctl_code: FSCTL_VALIDATE_NEGOTIATE_INFO,
        file_id: NO_FILE,
        input: validate_negotiate_input(&negotiate).expect("encodes"),
        max_output_response: 24,
        flags: crate::ioctl::IS_FSCTL,
    };
    let message = raw.send(Command::Ioctl, tree, |enc| validate.encode(enc));
    assert_eq!(status(&message), NtStatus::SUCCESS);
    assert_eq!(
        IoctlResponse::decode(&message).expect("an answer").output,
        validate_negotiate_output(&response).to_vec()
    );

    // A negotiation someone altered ends the connection.
    let mut altered = negotiate.clone();
    altered.dialects = Vec::from([Dialect::Smb302.code()]);
    let tampered = IoctlRequest {
        input: validate_negotiate_input(&altered).expect("encodes"),
        ..validate
    };
    let mut enc = Encoder::new();
    Header {
        credit_charge: 1,
        status: NtStatus::SUCCESS,
        command: Command::Ioctl,
        credits: 1,
        flags: Flags::NONE,
        next_command: 0,
        message_id: raw.next_id,
        address: crate::header::Address::Sync { tree_id: tree },
        session_id: raw.session,
        signature: [0; 16],
    }
    .encode(&mut enc);
    tampered.encode(&mut enc);
    let message = enc.finish().expect("encodes");
    let mut frame = alloc::vec![0; crate::crypt::TRANSFORM_HEADER_LEN];
    frame.extend_from_slice(&message);
    raw.keys
        .as_mut()
        .expect("keys")
        .seal(raw.session, &mut frame)
        .expect("seals");
    let mut bytes = crate::frame::prefix(frame.len()).expect("fits").to_vec();
    bytes.extend_from_slice(&frame);
    assert_eq!(
        raw.server.receive(&bytes, &mut raw.env),
        Err(SmbError::Integrity)
    );
}

#[test]
fn a_renewal_proves_the_account_again_and_a_refused_one_leaves_the_session() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.client
        .reauthenticate(mechanism(PASSWORD, "cifs/nas.local"))
        .expect("starts");
    rig.pump().expect("renews");
    assert_eq!(rig.events(), [Event::Renewed]);
    rig.client
        .reauthenticate(mechanism("wrong", "cifs/nas.local"))
        .expect("starts");
    rig.pump().expect("refused, not dropped");
    assert!(matches!(
        rig.events()[..],
        [Event::Rejected(NtStatus::LOGON_FAILURE)]
    ));
    rig.client
        .reauthenticate(mechanism(PASSWORD, "cifs/nas.local"))
        .expect("starts");
    rig.pump().expect("renews after a refusal");
    assert_eq!(rig.events(), [Event::Renewed]);
    rig.system.share.put("still", b"here");
    let request = create(&["still"], Disposition::Open, read_write());
    opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc)));
}

#[test]
fn a_session_naming_the_one_it_replaces_is_reported_for_the_front_to_end() {
    let mut first = Rig::signed_in();
    let previous = first.server.sessions[0].id;
    let mut rig = Rig::new();
    rig.env = CountingEnv(99);
    rig.pump().expect("negotiates");
    rig.events();
    rig.client
        .authenticate(mechanism(PASSWORD, "cifs/nas.local"), SEED, Some(previous))
        .expect("starts");
    rig.pump().expect("signs in");
    let session = rig.server.sessions[0].id;
    assert_eq!(rig.system.replaced, [(session, previous)]);
    assert!(first.system.replaced.is_empty());
    assert_eq!(first.events(), []);
}

#[test]
fn a_connection_holds_no_more_sessions_than_its_bound() {
    let mut raw = Raw::new(ServerConfig {
        limits: Limits {
            sessions: 1,
            ..Limits::DEFAULT
        },
        ..config()
    });
    let request = negotiate_request(&[Dialect::Smb302], true);
    raw.send(Command::Negotiate, 0, |enc| request.encode(enc));
    assert_eq!(
        sign_in_by_hand(&mut raw, Some(&[crate::ntlm::OID][..])),
        NtStatus::SUCCESS
    );
    raw.session = 0;
    assert_eq!(
        sign_in_by_hand(&mut raw, Some(&[crate::ntlm::OID][..])),
        NtStatus::INSUFF_SERVER_RESOURCES
    );
}

#[test]
fn an_expired_session_ends_and_its_requests_answer_as_deleted() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    let session = rig.server.sessions[0].id;
    rig.server.expire(session);
    rig.system
        .serve(&mut rig.server, &mut rig.env)
        .expect("served");
    assert_eq!(rig.system.closed_sessions, [session]);
    let request = create(&["x"], Disposition::OpenIf, read_write());
    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::Create,
                &|enc| request.encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    // The session's keys went with it, so its sealed request is refused whole.
    assert!(rig.pump().is_err());
    assert!(rig.server.is_closed(), "{tickets:?}");
}

/// The session the rig signed in.
fn session_of(rig: &Rig) -> u64 {
    rig.session.expect("signed in")
}

fn asked_lease(key: u8, state: LeaseState, version: LeaseVersion) -> Lease {
    Lease {
        key: [key; 16],
        state,
        parent: (version == LeaseVersion::Two).then_some([0x70; 16]),
        epoch: if version == LeaseVersion::Two { 4 } else { 0 },
        breaking: false,
        version,
    }
}

#[test]
fn leasing_is_offered_and_a_lease_is_answered_in_the_version_it_was_asked_in() {
    let mut rig = Rig::signed_in();
    let negotiated = rig.client.negotiated().expect("negotiated");
    assert!(negotiated.capabilities.contains(Capabilities::LEASING));
    assert!(!negotiated
        .capabilities
        .contains(Capabilities::DIRECTORY_LEASING));
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("doc.txt", b"text");
    let all = LeaseState::READ
        .with(LeaseState::HANDLE)
        .with(LeaseState::WRITE);
    let access = Access::READ_DATA.with(Access::WRITE_DATA);
    for version in [LeaseVersion::Two, LeaseVersion::One] {
        let key = if version == LeaseVersion::Two { 1 } else { 2 };
        let request = CreateRequest {
            lease: Some(asked_lease(key, all, version)),
            ..create(&["doc.txt"], Disposition::Open, access)
        };
        let response = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc)));
        assert_eq!(response.oplock, OplockLevel::Lease);
        let lease = response.lease.expect("answered");
        assert_eq!(lease.version, version);
        assert_eq!(lease.key, [key; 16]);
        assert_eq!(lease.state, all);
        if version == LeaseVersion::Two {
            assert_eq!(lease.epoch, 5, "the asked epoch, moved once by the grant");
            assert_eq!(lease.parent, Some([0x70; 16]));
        } else {
            assert_eq!((lease.epoch, lease.parent), (0, None));
        }
    }
    let unasked = create(&["doc.txt"], Disposition::Open, access);
    let response = opened(&rig.one(tree, Command::Create, &|enc| unasked.encode(enc)));
    assert_eq!((response.oplock, response.lease), (OplockLevel::None, None));
}

#[test]
fn a_lease_break_reaches_the_client_and_only_an_answer_to_it_is_accepted() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("doc.txt", b"text");
    let all = LeaseState::READ
        .with(LeaseState::HANDLE)
        .with(LeaseState::WRITE);
    let request = CreateRequest {
        lease: Some(asked_lease(9, all, LeaseVersion::Two)),
        ..create(&["doc.txt"], Disposition::Open, read_write())
    };
    let _ = opened(&rig.one(tree, Command::Create, &|enc| request.encode(enc)));
    let ack = |key: u8, state: LeaseState| LeaseAck {
        key: [key; 16],
        state,
    };
    let acked = |rig: &mut Rig, key: u8, state: LeaseState| {
        let message = rig.one(tree, Command::OplockBreak, &|enc| {
            ack(key, state).encode(enc);
        });
        (status(&message), LeaseAck::decode(&message).ok())
    };
    assert_eq!(
        acked(&mut rig, 9, LeaseState::READ).0,
        NtStatus::UNSUCCESSFUL,
        "no break waits"
    );

    let notice = rig.system.share.break_lease([9; 16], LeaseState::READ);
    let session = session_of(&rig);
    rig.server
        .lease_break(session + 1, &notice)
        .expect("a session gone is told nothing");
    rig.pump().expect("still open");
    assert!(rig.events().is_empty());
    rig.server.lease_break(session, &notice).expect("sent");
    rig.pump().expect("carried");
    match &rig.events()[..] {
        [Event::Break { message }] => {
            let header = Header::decode(message).expect("a header");
            assert_eq!(header.message_id, u64::MAX);
            assert_eq!(header.session_id, 0, "under no session");
            assert_eq!(BreakNotice::decode(message), Ok(BreakNotice::Lease(notice)));
        }
        other => panic!("{other:?}"),
    }
    assert!(notice.ack_required && notice.epoch == 6);
    assert_eq!(
        acked(&mut rig, 9, LeaseState::READ.with(LeaseState::HANDLE)).0,
        NtStatus::REQUEST_NOT_ACCEPTED,
        "more than the break leaves"
    );
    assert_eq!(
        acked(&mut rig, 8, LeaseState::READ).0,
        NtStatus::OBJECT_NAME_NOT_FOUND
    );
    assert_eq!(
        acked(&mut rig, 9, LeaseState::READ),
        (NtStatus::SUCCESS, Some(ack(9, LeaseState::READ)))
    );
    let oplock_ack = rig.one(tree, Command::OplockBreak, &|enc| {
        enc.u16(24);
        enc.zeros(6);
        enc.bytes(&[0; 16]);
    });
    assert_eq!(
        status(&oplock_ack),
        NtStatus::INVALID_OPLOCK_PROTOCOL,
        "no oplock is granted"
    );
}

/// A signed-in rig with the folder `docs` open: its tree, the folder's file
/// id, and the share's handle for it.
fn watched_folder() -> (Rig, u32, FileId, u64) {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put_directory("docs");
    rig.system.share.put("note.txt", b"n");
    let directory = CreateRequest {
        options: CreateOptions::DIRECTORY_FILE,
        ..create(&["docs"], Disposition::Open, Access::READ_DATA)
    };
    let dir = opened(&rig.one(tree, Command::Create, &|enc| directory.encode(enc))).file_id;
    let handle = rig.system.share.open_handles().pop().expect("an open");
    (rig, tree, dir, handle)
}

fn watch(file_id: FileId, length: u32) -> ChangeNotifyRequest {
    ChangeNotifyRequest {
        watch_tree: false,
        output_length: length,
        file_id,
        filter: NotifyFilter::FILE_NAME,
    }
}

#[test]
fn a_watch_of_anything_but_a_folder_or_asking_past_the_bound_is_refused() {
    let (mut rig, tree, dir, _) = watched_folder();
    let note = opened(&rig.one(tree, Command::Create, &|enc| {
        create(&["note.txt"], Disposition::Open, Access::READ_DATA).encode(enc);
    }))
    .file_id;
    assert_eq!(
        status(&rig.one(tree, Command::ChangeNotify, &|enc| {
            watch(note, 4096).encode(enc);
        })),
        NtStatus::INVALID_PARAMETER,
        "only a directory is watched"
    );
    let too_long = rig.one(tree, Command::ChangeNotify, &|enc| {
        enc.u16(32);
        enc.u16(0);
        enc.u32(u32::try_from(MAX_CHANGES + 1).expect("fits"));
        enc.bytes(&dir);
        enc.u32(NotifyFilter::FILE_NAME.bits());
        enc.u32(0);
    });
    assert_eq!(
        status(&too_long),
        NtStatus::INVALID_PARAMETER,
        "no more than a change response carries"
    );
}

#[test]
fn a_watch_is_answered_pending_then_with_its_changes_or_a_reread() {
    let (mut rig, tree, dir, handle) = watched_folder();
    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::ChangeNotify,
                &|enc| watch(dir, 4096).encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("pending");
    assert!(
        rig.events().is_empty(),
        "the interim response is the client's own business"
    );
    let change = Noticed {
        action: Some(Action::Added),
        path: path(&["new.txt"]),
    };
    rig.system
        .share
        .changed(handle, Vec::from([change.clone()]));
    rig.pump().expect("answered");
    match &rig.events()[..] {
        [Event::Response { ticket, message }] if *ticket == tickets[0] => {
            assert_eq!(status(message), NtStatus::SUCCESS);
            let response = ChangeNotifyResponse::decode(message).expect("a response");
            let changes: Vec<_> = response
                .changes()
                .collect::<Result<_, _>>()
                .expect("records");
            assert_eq!(changes, core::slice::from_ref(&change));
        }
        other => panic!("{other:?}"),
    }

    // More than the client allowed: the whole directory is to be re-read.
    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::ChangeNotify,
                &|enc| watch(dir, 8).encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("pending");
    rig.system.share.changed(handle, Vec::from([change]));
    rig.pump().expect("answered");
    match &rig.events()[..] {
        [Event::Response { ticket, message }] if *ticket == tickets[0] => {
            assert_eq!(status(message), NtStatus::NOTIFY_ENUM_DIR);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_waiting_watch_is_cancelled_or_cleaned_up_with_its_folder() {
    let (mut rig, tree, dir, _) = watched_folder();
    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::ChangeNotify,
                &|enc| watch(dir, 4096).encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("pending");
    rig.client.cancel(tickets[0]).expect("cancels");
    rig.pump().expect("cancelled");
    match &rig.events()[..] {
        [Event::Response { ticket, message }] if *ticket == tickets[0] => {
            assert_eq!(status(message), NtStatus::CANCELLED);
        }
        other => panic!("{other:?}"),
    }

    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::ChangeNotify,
                &|enc| watch(dir, 4096).encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("pending");
    let close = CloseRequest {
        post_query: false,
        file_id: dir,
    };
    let closing = rig
        .client
        .send(
            tree,
            &[send(Command::Close, &|enc| close.encode(enc), Flags::NONE)],
        )
        .expect("sends");
    rig.pump().expect("closed and cleaned up");
    let answers: Vec<(Ticket, NtStatus)> = rig
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Response { ticket, message } => Some((ticket, status(&message))),
            _ => None,
        })
        .collect();
    assert!(
        answers.contains(&(closing[0], NtStatus::SUCCESS)),
        "{answers:?}"
    );
    assert!(
        answers.contains(&(tickets[0], NtStatus::NOTIFY_CLEANUP)),
        "{answers:?}"
    );
}

#[test]
fn a_waiting_create_goes_pending_only_with_nothing_after_it_in_its_frame() {
    let mut rig = Rig::signed_in();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put("doc.txt", b"text");
    rig.system.share.hold_opens(true);
    let request = create(
        &["doc.txt"],
        Disposition::Open,
        Access::READ_DATA.with(Access::WRITE_DATA),
    );
    let tickets = rig
        .client
        .send(
            tree,
            &[send(
                Command::Create,
                &|enc| request.encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("waits");
    let token = rig.system.share.held_tokens()[0];
    rig.server.going_async(token).expect("pending");
    rig.pump().expect("interim");
    assert!(rig.events().is_empty(), "only the interim response went");
    rig.system.share.hold_opens(false);
    rig.pump().expect("answered");
    match &rig.events()[..] {
        [Event::Response { ticket, message }] if *ticket == tickets[0] => {
            let header = Header::decode(message).expect("a header");
            assert!(
                matches!(header.address, Address::Async { .. }),
                "answered as it went pending"
            );
            assert_eq!(status(message), NtStatus::SUCCESS);
            assert_ne!(
                CreateResponse::decode(message).expect("a create").file_id,
                NO_FILE
            );
        }
        other => panic!("{other:?}"),
    }

    // A create a related request follows keeps its frame waiting.
    rig.system.share.hold_opens(true);
    let read = ReadRequest {
        padding: 0,
        length: 4,
        offset: 0,
        file_id: NO_FILE,
        minimum: 0,
    };
    let tickets = rig
        .client
        .send(
            tree,
            &[
                send(Command::Create, &|enc| request.encode(enc), Flags::NONE),
                send(
                    Command::Read,
                    &|enc| read.encode(enc),
                    Flags::RELATED_OPERATIONS,
                ),
            ],
        )
        .expect("sends");
    rig.pump().expect("waits");
    let token = rig.system.share.held_tokens()[0];
    rig.server.going_async(token).expect("stays");
    rig.pump().expect("nothing yet");
    assert!(rig.events().is_empty());
    rig.system.share.hold_opens(false);
    rig.pump().expect("answered");
    let statuses: Vec<NtStatus> = rig
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Response { ticket, message } if tickets.contains(&ticket) => {
                Some(status(&message))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        statuses,
        [NtStatus::SUCCESS, NtStatus::SUCCESS],
        "the read inherited the open"
    );
}

#[test]
fn requests_answered_pending_are_held_within_their_bound() {
    let mut rig = Rig::new();
    rig.server = Server::new(
        ServerConfig {
            limits: Limits {
                async_requests: 1,
                ..Limits::DEFAULT
            },
            ..config()
        },
        Duration64::from_secs(10),
    );
    rig.pump().expect("negotiates");
    let _ = rig.events();
    rig.client
        .authenticate(mechanism(PASSWORD, "cifs/nas.local"), SEED, None)
        .expect("starts");
    rig.pump().expect("signs in");
    let _ = rig.events();
    let tree = rig.tree(SHARE).expect("connects").id;
    rig.system.share.put_directory("docs");
    let directory = CreateRequest {
        options: CreateOptions::DIRECTORY_FILE,
        ..create(&["docs"], Disposition::Open, Access::READ_DATA)
    };
    let dir = opened(&rig.one(tree, Command::Create, &|enc| directory.encode(enc))).file_id;
    let watch = ChangeNotifyRequest {
        watch_tree: false,
        output_length: 4096,
        file_id: dir,
        filter: NotifyFilter::FILE_NAME,
    };
    let _ = rig
        .client
        .send(
            tree,
            &[send(
                Command::ChangeNotify,
                &|enc| watch.encode(enc),
                Flags::NONE,
            )],
        )
        .expect("sends");
    rig.pump().expect("pending");
    assert_eq!(
        status(&rig.one(tree, Command::ChangeNotify, &|enc| watch.encode(enc))),
        NtStatus::INSUFFICIENT_RESOURCES
    );
}
