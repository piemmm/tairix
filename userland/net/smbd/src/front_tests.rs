//! The front's part in a connection, over a host and commons held in memory:
//! sign-ins checked against the front's own challenges, the kernel and the
//! names this server answers to; tree connects delegated through an opener;
//! share modes and locks kept across connections.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use tairix_abi::ntlm::{NtlmVerified, NtlmVerifyRequest};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::{Errno, ProcId};
use tairix_hash::HashSeed;
use tairix_log::{EventId, Field, Level};
use tairix_shareconfig::SharesConfig;
use tairix_smb::file::create::{Access, Disposition, ShareAccess};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::FileAttributes;
use tairix_smb::server::op::{FileAnswer, FileOp, LockRange, Open, OpenOptions, Shape};
use tairix_smb::server::{Answer, Limits, Names, Request, ServerConfig, SignIn, TreeAccess};
use tairix_smb::status::NtStatus;

use super::{server_names, Commons, ConnKey, Connection, Host, Notice, Port};
use crate::frames::{
    FileKey, FromFiles, FromOpener, FromProtocol, ToFiles, ToProtocol, VolumeName,
};

const DOCUMENT: &str = "share.photos.name Family Photos\n\
    share.photos.path /Users/alice/Pictures\n\
    share.photos.user.1001 rw\n\
    share.photos.group.100 ro\n";

const PEER: [u8; 16] = [192, 0, 2, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[derive(Default)]
struct Record {
    to_protocol: Vec<ToProtocol>,
    to_files: Vec<(u64, ToFiles)>,
    files_spawned: Vec<(u64, u32)>,
    files_ended: Vec<u64>,
    openers: Vec<(u64, u32, String, ProcId)>,
    openers_ended: Vec<u64>,
    events: Vec<EventId>,
    verified: u32,
}

/// What the kernel answers a sign-in: uid, gid, groups and the target named.
type Verdict = (u32, u32, Vec<u32>, Option<Vec<u8>>);

/// A host whose kernel verifies one account, uid 1001 or as set.
struct FakeHost {
    record: Rc<RefCell<Record>>,
    uptime: Cell<i64>,
    random: u8,
    verdict: Result<Verdict, Errno>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            record: Rc::new(RefCell::new(Record::default())),
            uptime: Cell::new(100),
            random: 1,
            verdict: Ok((1001, 1001, Vec::new(), None)),
        }
    }

    fn take_protocol(&self) -> Vec<ToProtocol> {
        core::mem::take(&mut self.record.borrow_mut().to_protocol)
    }

    fn take_files(&self) -> Vec<(u64, ToFiles)> {
        core::mem::take(&mut self.record.borrow_mut().to_files)
    }
}

impl Host for FakeHost {
    type Files = u64;
    type Opener = u64;

    fn uptime(&self) -> Duration64 {
        Duration64::from_secs(self.uptime.get())
    }

    fn wall(&self) -> Time64 {
        Time64::from_secs(1_790_000_000)
    }

    fn random(&mut self, out: &mut [u8]) {
        self.random = self.random.wrapping_add(1);
        out.fill(self.random);
    }

    fn to_protocol(&mut self, frame: &ToProtocol) {
        let copy = ToProtocol::decode(&frame.encode().expect("encodes")).expect("decodes");
        self.record.borrow_mut().to_protocol.push(copy);
    }

    fn to_client(&mut self, _bytes: &[u8]) {}

    fn verify(&mut self, _request: &NtlmVerifyRequest<'_>) -> Result<NtlmVerified, Errno> {
        self.record.borrow_mut().verified += 1;
        let (uid, gid, groups, target) = self.verdict.clone()?;
        NtlmVerified::new((uid, gid, &groups), [0x5a; 16], target.as_deref())
    }

    fn spawn_files(&mut self, session: u64, uid: u32) -> Result<(u64, ProcId), Errno> {
        self.record.borrow_mut().files_spawned.push((session, uid));
        Ok((session, ProcId::from_raw([0xf1; 16])))
    }

    fn to_files(&mut self, files: &u64, frame: &ToFiles) {
        let copy = ToFiles::decode(&frame.encode().expect("encodes")).expect("decodes");
        self.record.borrow_mut().to_files.push((*files, copy));
    }

    fn end_files(&mut self, files: u64) {
        self.record.borrow_mut().files_ended.push(files);
    }

    fn spawn_opener(
        &mut self,
        token: u64,
        uid: u32,
        share: &str,
        recipient: ProcId,
    ) -> Result<(u64, ProcId), Errno> {
        self.record
            .borrow_mut()
            .openers
            .push((token, uid, String::from(share), recipient));
        Ok((token, ProcId::from_raw([0x0e; 16])))
    }

    fn end_opener(&mut self, opener: u64) {
        self.record.borrow_mut().openers_ended.push(opener);
    }

    fn log(&self, _level: Level, id: EventId, _message: &str, _fields: &[Field<'_>]) {
        self.record.borrow_mut().events.push(id);
    }
}

struct FakePort {
    commons: RefCell<Commons>,
    posted: RefCell<Vec<(ConnKey, Notice)>>,
}

impl FakePort {
    fn new() -> Self {
        let mut commons = Commons::new(HashSeed::from_words(3, 4));
        commons.set_config(Arc::new(SharesConfig::parse(DOCUMENT).expect("parses")));
        Self {
            commons: RefCell::new(commons),
            posted: RefCell::new(Vec::new()),
        }
    }
}

impl Port for FakePort {
    fn commons<R>(&self, f: impl FnOnce(&mut Commons) -> R) -> R {
        f(&mut self.commons.borrow_mut())
    }

    fn post(&self, to: ConnKey, notice: Notice) {
        self.posted.borrow_mut().push((to, notice));
    }
}

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: [1; 16],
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

fn connection(key: ConnKey, host: &mut FakeHost) -> Connection<FakeHost> {
    let connection = Connection::start(key, PEER, config(), HashSeed::from_words(5, 6), host);
    let started = host.take_protocol();
    assert!(matches!(started[..], [ToProtocol::Start { .. }]));
    connection
}

fn request(
    connection: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    request: Request,
) -> Vec<ToProtocol> {
    connection.protocol(host, port, FromProtocol::Request(request));
    host.take_protocol()
}

/// The challenge the front issued under `token`.
fn challenge(
    connection: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    token: u64,
) -> [u8; 8] {
    match &request(connection, host, port, Request::Challenge { token })[..] {
        [ToProtocol::Answer {
            answer: Answer::Challenge(challenge),
            ..
        }] => *challenge,
        other => panic!("{other:?}"),
    }
}

fn sign_in(server_challenge: [u8; 8]) -> SignIn {
    SignIn {
        user: Vec::from(*b"a\0l\0i\0c\0e\0"),
        domain: Vec::new(),
        server_challenge,
        proof: [2; 16],
        blob: Vec::from([1, 1, 0, 0]),
    }
}

/// Sign `session` in; the shares answered.
fn signed_in(
    connection: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    session: u64,
) -> Result<Vec<String>, NtStatus> {
    let issued = challenge(connection, host, port, 1);
    let answers = request(
        connection,
        host,
        port,
        Request::Verify {
            token: 2,
            session,
            sign_in: sign_in(issued),
        },
    );
    match answers.into_iter().next() {
        Some(ToProtocol::Answer {
            answer: Answer::Verified(verified),
            ..
        }) => verified.map(|verified| {
            verified
                .shares
                .iter()
                .map(|share| share.name.clone())
                .collect()
        }),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_sign_in_is_verified_only_against_a_challenge_this_connection_issued() {
    let mut host = FakeHost::new();
    let port = FakePort::new();
    let mut conn = connection(1, &mut host);
    let forged = request(
        &mut conn,
        &mut host,
        &port,
        Request::Verify {
            token: 2,
            session: 9,
            sign_in: sign_in([0xee; 8]),
        },
    );
    assert!(matches!(
        forged[..],
        [ToProtocol::Answer {
            answer: Answer::Verified(Err(NtStatus::LOGON_FAILURE)),
            ..
        }]
    ));
    assert_eq!(
        host.record.borrow().verified,
        0,
        "the kernel was never asked"
    );
    assert_eq!(
        signed_in(&mut conn, &mut host, &port, 9),
        Ok(Vec::from([String::from("Family Photos")]))
    );
    assert_eq!(host.record.borrow().verified, 1);
    assert!(conn.signed_in());
    let issued = challenge(&mut conn, &mut host, &port, 3);
    let first = sign_in(issued);
    request(
        &mut conn,
        &mut host,
        &port,
        Request::Verify {
            token: 4,
            session: 10,
            sign_in: first.clone(),
        },
    );
    let replayed = request(
        &mut conn,
        &mut host,
        &port,
        Request::Verify {
            token: 5,
            session: 11,
            sign_in: first,
        },
    );
    assert!(
        matches!(
            replayed[..],
            [ToProtocol::Answer {
                answer: Answer::Verified(Err(_)),
                ..
            }]
        ),
        "a challenge verifies once"
    );
    assert_eq!(host.record.borrow().verified, 2);
}

#[test]
fn a_source_that_keeps_failing_waits_before_the_kernel_is_asked_again() {
    let mut host = FakeHost::new();
    host.verdict = Err(Errno::PermissionDenied);
    let port = FakePort::new();
    let mut conn = connection(1, &mut host);
    for _ in 0..=tairix_users::FREE_ATTEMPTS {
        assert_eq!(
            signed_in(&mut conn, &mut host, &port, 9),
            Err(NtStatus::LOGON_FAILURE)
        );
    }
    let asked = host.record.borrow().verified;
    assert_eq!(asked, tairix_users::FREE_ATTEMPTS + 1);
    host.verdict = Ok((1001, 1001, Vec::new(), None));
    assert_eq!(
        signed_in(&mut conn, &mut host, &port, 9),
        Err(NtStatus::LOGON_FAILURE)
    );
    assert_eq!(
        host.record.borrow().verified,
        asked,
        "cooling down, not asked"
    );
    let wait = i64::try_from(tairix_users::COOLDOWN_BASE_SECS).expect("fits");
    host.uptime.set(host.uptime.get() + wait);
    assert!(
        signed_in(&mut conn, &mut host, &port, 9).is_ok(),
        "once the wait is over"
    );
}

#[test]
fn a_sign_in_bound_to_another_host_is_refused() {
    let mut host = FakeHost::new();
    let port = FakePort::new();
    let target =
        |name: &str| -> Vec<u8> { name.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    host.verdict = Ok((1001, 1001, Vec::new(), Some(target("cifs/evil.example"))));
    let mut conn = connection(1, &mut host);
    assert_eq!(
        signed_in(&mut conn, &mut host, &port, 9),
        Err(NtStatus::LOGON_FAILURE)
    );
    host.verdict = Ok((1001, 1001, Vec::new(), Some(target("CIFS/NAS.local"))));
    assert!(signed_in(&mut conn, &mut host, &port, 9).is_ok());
}

/// A client naming the server by the address it connected to — what a mount
/// of `//127.0.0.1/share` sends — binds this server, though no name says so.
#[test]
fn a_sign_in_naming_the_address_the_connection_reached_is_accepted() {
    let mut host = FakeHost::new();
    let port = FakePort::new();
    let target = "cifs/127.0.0.1"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    host.verdict = Ok((1001, 1001, Vec::new(), Some(target)));
    let mut reached = config();
    reached.names.targets.push(String::from("127.0.0.1"));
    let mut conn = Connection::start(1, PEER, reached, HashSeed::from_words(5, 6), &mut host);
    host.take_protocol();
    assert!(signed_in(&mut conn, &mut host, &port, 9).is_ok());
}

/// Connect `session` to `name` under `token`, the opener granting `access`;
/// the answer.
fn connect(
    conn: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    session: u64,
    token: u64,
    tree: u32,
    granted: TreeAccess,
) -> Vec<ToProtocol> {
    let early = request(
        conn,
        host,
        port,
        Request::Connect {
            token,
            session,
            share: String::from("family photos"),
            tree,
        },
    );
    if !early.is_empty() {
        return early;
    }
    let volume = VolumeName {
        label: String::from("Home"),
        filesystem: String::from("ARXFS"),
        serial: 1,
    };
    conn.opener(
        host,
        token,
        FromOpener::Granted {
            handle: 44,
            access: granted,
            volume,
        },
    );
    let sent = host.take_files();
    let Some((
        _,
        ToFiles::Folder {
            tree: folder_tree,
            access,
            ..
        },
    )) = sent.into_iter().last()
    else {
        panic!("the folder is handed to the file worker");
    };
    assert_eq!(folder_tree, tree);
    conn.files(
        host,
        port,
        session,
        FromFiles::Folder {
            tree,
            result: Ok(()),
        },
    );
    let _ = access;
    host.take_protocol()
}

#[test]
fn a_tree_connect_is_delegated_through_an_opener_no_wider_than_it_grants() {
    let mut host = FakeHost::new();
    let port = FakePort::new();
    let mut conn = connection(1, &mut host);
    signed_in(&mut conn, &mut host, &port, 9).expect("signed in");
    let answers = connect(&mut conn, &mut host, &port, 9, 20, 1, TreeAccess::ReadOnly);
    assert!(
        matches!(
            answers[..],
            [ToProtocol::Answer {
                token: 20,
                answer: Answer::Connected(Ok(TreeAccess::ReadOnly)),
            }]
        ),
        "the opener's narrower reading stands: {answers:?}"
    );
    let record = host.record.borrow();
    assert_eq!(
        record.files_spawned,
        [(9, 1001)],
        "a file worker as the account"
    );
    assert_eq!(
        record.openers,
        [(
            20,
            1001,
            String::from("photos"),
            ProcId::from_raw([0xf1; 16])
        )],
        "an opener as the account, for the share's id and the file worker"
    );
    assert_eq!(
        record.openers_ended,
        [20],
        "let go once the folder is taken"
    );
}

#[test]
fn a_tree_connect_the_account_may_not_make_or_the_opener_refuses_fails() {
    let mut host = FakeHost::new();
    host.verdict = Ok((1003, 1003, Vec::new(), None));
    let port = FakePort::new();
    let mut conn = connection(1, &mut host);
    signed_in(&mut conn, &mut host, &port, 9).expect("signed in");
    let refused = connect(&mut conn, &mut host, &port, 9, 20, 1, TreeAccess::ReadWrite);
    assert!(matches!(
        refused[..],
        [ToProtocol::Answer {
            answer: Answer::Connected(Err(NtStatus::ACCESS_DENIED)),
            ..
        }]
    ));
    assert!(
        host.record.borrow().openers.is_empty(),
        "nothing was started"
    );
    let mut host = FakeHost::new();
    let mut conn = connection(2, &mut host);
    signed_in(&mut conn, &mut host, &port, 9).expect("signed in");
    request(
        &mut conn,
        &mut host,
        &port,
        Request::Connect {
            token: 21,
            session: 9,
            share: String::from("Family Photos"),
            tree: 1,
        },
    );
    conn.opener(&mut host, 21, FromOpener::Refused(NtStatus::ACCESS_DENIED));
    let answers = host.take_protocol();
    assert!(matches!(
        answers[..],
        [ToProtocol::Answer {
            token: 21,
            answer: Answer::Connected(Err(NtStatus::ACCESS_DENIED))
        }]
    ));
    request(
        &mut conn,
        &mut host,
        &port,
        Request::Connect {
            token: 22,
            session: 9,
            share: String::from("Family Photos"),
            tree: 2,
        },
    );
    conn.opener_ended(&mut host, 22);
    let answers = host.take_protocol();
    assert!(
        matches!(
            answers[..],
            [ToProtocol::Answer {
                token: 22,
                answer: Answer::Connected(Err(NtStatus::BAD_NETWORK_NAME))
            }]
        ),
        "an opener that ended unheard"
    );
}

/// Ask the front a file operation on tree 1 of `session`; what it answered
/// at once.
fn file_op(
    conn: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    session: u64,
    token: u64,
    op: FileOp,
) -> Vec<ToProtocol> {
    request(
        conn,
        host,
        port,
        Request::File {
            token,
            session,
            tree: 1,
            op,
        },
    )
}

fn open(handle: u64, share: ShareAccess) -> FileOp {
    FileOp::Open(Open {
        handle,
        path: SharePath::parse("db").expect("a path"),
        disposition: Disposition::Open,
        shape: Shape::File,
        access: Access::READ_DATA.with(Access::WRITE_DATA),
        share,
        options: OpenOptions::from_bits(0),
        attributes: FileAttributes::from_bits(0),
        allocation: None,
        lease: None,
    })
}

const KEY: FileKey = FileKey {
    volume: [7; 16],
    node: 99,
};

/// Open `handle` on the shared file through the front, admitted or not.
fn opened(
    conn: &mut Connection<FakeHost>,
    host: &mut FakeHost,
    port: &FakePort,
    session: u64,
    token: u64,
    handle: u64,
    share: ShareAccess,
) -> Option<NtStatus> {
    request(
        conn,
        host,
        port,
        Request::File {
            token,
            session,
            tree: 1,
            op: open(handle, share),
        },
    );
    assert!(
        matches!(host.take_files()[..], [(_, ToFiles::Op { .. })]),
        "forwarded"
    );
    conn.files(
        host,
        port,
        session,
        FromFiles::Admit {
            token,
            key: KEY,
            access: Access::READ_DATA.with(Access::WRITE_DATA),
            share,
            directory: false,
        },
    );
    let admitted = match &host.take_files()[..] {
        [(_, ToFiles::Admitted { result, .. })] => *result,
        other => panic!("{other:?}"),
    };
    let result = admitted.map(|()| FileAnswer::Done);
    conn.files(host, port, session, FromFiles::Done { token, result });
    host.take_protocol();
    admitted.err()
}

fn ready(key: ConnKey, host: &mut FakeHost, port: &FakePort, session: u64) -> Connection<FakeHost> {
    let mut conn = connection(key, host);
    signed_in(&mut conn, host, port, session).expect("signed in");
    connect(&mut conn, host, port, session, 20, 1, TreeAccess::ReadWrite);
    host.take_files();
    conn
}

/// The handle break connection 2's open owes connection 1's session 9: asked
/// of the holder, relayed to its file worker, answered, and the answer
/// carried back.
fn relay_handle_break(
    a: &mut Connection<FakeHost>,
    host_a: &mut FakeHost,
    b: &mut Connection<FakeHost>,
    host_b: &mut FakeHost,
    port: &FakePort,
) {
    let posted: Vec<(ConnKey, Notice)> = core::mem::take(&mut port.posted.borrow_mut());
    let [(
        1,
        ask @ Notice::BreakHandles {
            file,
            session: 9,
            from: 2,
            ..
        },
    )] = posted[..]
    else {
        panic!("{posted:?}");
    };
    assert_eq!(file, KEY);
    a.notice(host_a, port, ask);
    let relayed = host_a.take_files();
    let [(9, ToFiles::BreakHandles { file: KEY, ticket })] = relayed[..] else {
        panic!("{relayed:?}");
    };
    a.files(host_a, port, 9, FromFiles::HandlesBroken { ticket });
    let answered: Vec<(ConnKey, Notice)> = core::mem::take(&mut port.posted.borrow_mut());
    let [(
        2,
        reply @ Notice::HandlesBroken {
            conn: 1,
            session: 9,
            ..
        },
    )] = answered[..]
    else {
        panic!("{answered:?}");
    };
    b.notice(host_b, port, reply);
}

#[test]
fn opens_on_every_connection_share_one_files_sharing() {
    let port = FakePort::new();
    let mut host_a = FakeHost::new();
    let mut a = ready(1, &mut host_a, &port, 9);
    let mut host_b = FakeHost::new();
    let mut b = ready(2, &mut host_b, &port, 10);
    assert_eq!(
        opened(&mut a, &mut host_a, &port, 9, 30, 1, ShareAccess::READ),
        None
    );
    request(
        &mut b,
        &mut host_b,
        &port,
        Request::File {
            token: 31,
            session: 10,
            tree: 1,
            op: open(1, ShareAccess::READ),
        },
    );
    host_b.take_files();
    b.files(
        &mut host_b,
        &port,
        10,
        FromFiles::Admit {
            token: 31,
            key: KEY,
            access: Access::READ_DATA.with(Access::WRITE_DATA),
            share: ShareAccess::READ,
            directory: false,
        },
    );
    assert!(
        host_b.take_files().is_empty(),
        "held while the holder breaks its handles"
    );
    relay_handle_break(&mut a, &mut host_a, &mut b, &mut host_b, &port);
    assert!(
        matches!(
            host_b.take_files()[..],
            [(
                10,
                ToFiles::Admitted {
                    token: 31,
                    result: Err(NtStatus::SHARING_VIOLATION)
                }
            )]
        ),
        "the first open shares no writing, and its holder kept it"
    );
    request(
        &mut a,
        &mut host_a,
        &port,
        Request::File {
            token: 32,
            session: 9,
            tree: 1,
            op: FileOp::Close {
                handle: 1,
                metadata: false,
            },
        },
    );
    a.files(
        &mut host_a,
        &port,
        9,
        FromFiles::Done {
            token: 32,
            result: Ok(FileAnswer::Closed(None)),
        },
    );
    assert_eq!(
        opened(&mut b, &mut host_b, &port, 10, 33, 1, ShareAccess::READ),
        None,
        "once it closed"
    );
}

#[test]
fn a_read_another_connections_exclusive_lock_covers_is_refused_by_the_front() {
    let port = FakePort::new();
    let mut host_a = FakeHost::new();
    let mut a = ready(1, &mut host_a, &port, 9);
    let mut host_b = FakeHost::new();
    let mut b = ready(2, &mut host_b, &port, 10);
    let share_all = ShareAccess::READ.with(ShareAccess::WRITE);
    opened(&mut a, &mut host_a, &port, 9, 30, 1, share_all);
    opened(&mut b, &mut host_b, &port, 10, 31, 1, share_all);
    let lock = |handle| FileOp::Lock {
        handle,
        ranges: Vec::from([LockRange {
            offset: 0,
            length: 10,
            exclusive: true,
        }]),
        wait: false,
    };
    let granted = request(
        &mut a,
        &mut host_a,
        &port,
        Request::File {
            token: 40,
            session: 9,
            tree: 1,
            op: lock(1),
        },
    );
    assert!(matches!(
        granted[..],
        [ToProtocol::Answer {
            answer: Answer::File(Ok(FileAnswer::Done)),
            ..
        }]
    ));
    let read = request(
        &mut b,
        &mut host_b,
        &port,
        Request::File {
            token: 41,
            session: 10,
            tree: 1,
            op: FileOp::Read {
                handle: 1,
                offset: 5,
                length: 1,
            },
        },
    );
    assert!(matches!(
        read[..],
        [ToProtocol::Answer {
            answer: Answer::File(Err(NtStatus::FILE_LOCK_CONFLICT)),
            ..
        }]
    ));
    assert!(
        host_b.take_files().is_empty(),
        "refused by the front, never forwarded"
    );
}

#[test]
fn a_lock_waited_on_another_connection_is_granted_when_its_holder_closes() {
    let port = FakePort::new();
    let mut host_a = FakeHost::new();
    let mut a = ready(1, &mut host_a, &port, 9);
    let mut host_b = FakeHost::new();
    let mut b = ready(2, &mut host_b, &port, 10);
    let share_all = ShareAccess::READ.with(ShareAccess::WRITE);
    opened(&mut a, &mut host_a, &port, 9, 30, 1, share_all);
    opened(&mut b, &mut host_b, &port, 10, 31, 1, share_all);
    let lock = |handle| FileOp::Lock {
        handle,
        ranges: Vec::from([LockRange {
            offset: 0,
            length: 10,
            exclusive: true,
        }]),
        wait: false,
    };
    let granted = file_op(&mut a, &mut host_a, &port, 9, 40, lock(1));
    assert!(matches!(
        granted[..],
        [ToProtocol::Answer {
            answer: Answer::File(Ok(FileAnswer::Done)),
            ..
        }]
    ));
    let waiting = FileOp::Lock {
        handle: 1,
        ranges: Vec::from([LockRange {
            offset: 5,
            length: 1,
            exclusive: true,
        }]),
        wait: true,
    };
    assert!(
        file_op(&mut b, &mut host_b, &port, 10, 42, waiting).is_empty(),
        "it waits"
    );
    request(
        &mut a,
        &mut host_a,
        &port,
        Request::File {
            token: 43,
            session: 9,
            tree: 1,
            op: FileOp::Close {
                handle: 1,
                metadata: false,
            },
        },
    );
    a.files(
        &mut host_a,
        &port,
        9,
        FromFiles::Done {
            token: 43,
            result: Ok(FileAnswer::Closed(None)),
        },
    );
    let posted: Vec<(ConnKey, Notice)> = core::mem::take(&mut port.posted.borrow_mut());
    assert_eq!(
        posted,
        [(
            2,
            Notice::Settled {
                token: 42,
                result: Ok(())
            }
        )]
    );
    for (_, notice) in posted {
        b.notice(&mut host_b, &port, notice);
    }
    assert!(matches!(
        host_b.take_protocol()[..],
        [ToProtocol::Answer {
            token: 42,
            answer: Answer::File(Ok(FileAnswer::Done))
        }]
    ));
}

#[test]
fn a_changed_document_tells_each_session_and_withdraws_what_it_narrows() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = ready(1, &mut host, &port, 9);
    host.take_protocol();
    let narrowed = DOCUMENT.replace("share.photos.user.1001 rw", "share.photos.user.1001 ro");
    port.commons(|commons| {
        commons.set_config(Arc::new(SharesConfig::parse(&narrowed).expect("parses")));
    });
    conn.notice(&mut host, &port, Notice::Shares);
    let told = host.take_protocol();
    assert!(
        matches!(&told[..], [ToProtocol::Shares { session: 9, .. }, ToProtocol::Revoke { session: 9, share }] if share == "family photos"),
        "{told:?}"
    );
}

#[test]
fn a_session_signed_in_anew_ends_the_one_it_replaces_wherever_it_is() {
    let port = FakePort::new();
    let mut host_a = FakeHost::new();
    let mut a = connection(1, &mut host_a);
    signed_in(&mut a, &mut host_a, &port, 9).expect("signed in");
    let mut host_b = FakeHost::new();
    let mut b = connection(2, &mut host_b);
    signed_in(&mut b, &mut host_b, &port, 10).expect("signed in");
    request(
        &mut b,
        &mut host_b,
        &port,
        Request::Replaces {
            session: 10,
            previous: 9,
            uid: 1001,
        },
    );
    assert_eq!(
        port.posted.borrow()[..],
        [(1, Notice::Expire { session: 9 })]
    );
    port.posted.borrow_mut().clear();
    request(
        &mut b,
        &mut host_b,
        &port,
        Request::Replaces {
            session: 10,
            previous: 9,
            uid: 1002,
        },
    );
    assert!(
        port.posted.borrow().is_empty(),
        "another account's session is not its to end"
    );
}

#[test]
fn a_file_worker_that_ends_fails_what_it_held_and_its_session() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = ready(1, &mut host, &port, 9);
    host.take_protocol();
    request(
        &mut conn,
        &mut host,
        &port,
        Request::File {
            token: 50,
            session: 9,
            tree: 1,
            op: FileOp::Flush { handle: 3 },
        },
    );
    conn.files_ended(&mut host, &port, 9);
    let told = host.take_protocol();
    assert!(
        matches!(
            told[..],
            [
                ToProtocol::Answer {
                    token: 50,
                    answer: Answer::File(Err(NtStatus::INSUFF_SERVER_RESOURCES))
                },
                ToProtocol::Expire { session: 9 },
            ]
        ),
        "{told:?}"
    );
}

#[test]
fn a_closed_connection_lets_go_of_everything_it_held() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = ready(1, &mut host, &port, 9);
    opened(
        &mut conn,
        &mut host,
        &port,
        9,
        30,
        1,
        ShareAccess::from_bits(0),
    );
    conn.protocol(&mut host, &port, FromProtocol::Closed);
    assert!(conn.is_closed());
    assert_eq!(host.record.borrow().files_ended, [9]);
    port.commons(|commons| {
        assert!(commons.sessions.is_empty());
        assert!(commons.streams.check_write(1, 0, 1).is_ok());
    });
    let mut host_b = FakeHost::new();
    let mut b = ready(2, &mut host_b, &port, 10);
    assert_eq!(
        opened(
            &mut b,
            &mut host_b,
            &port,
            10,
            31,
            1,
            ShareAccess::from_bits(0)
        ),
        None,
        "its open is gone"
    );
}

#[test]
fn a_generator_wanting_fresh_keying_gets_it() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = connection(1, &mut host);
    conn.protocol(&mut host, &port, FromProtocol::WantSeed);
    assert!(matches!(host.take_protocol()[..], [ToProtocol::Reseed(_)]));
    conn.protocol(
        &mut host,
        &port,
        FromProtocol::Deadline(Some(Duration64::from_secs(130))),
    );
    assert_eq!(conn.deadline(), Some(Duration64::from_secs(130)));
    conn.tick(&mut host);
    assert!(matches!(host.take_protocol()[..], [ToProtocol::Tick(_)]));
}

#[test]
fn a_waiting_operation_goes_pending_breaks_reach_the_client_and_a_cancel_reaches_the_worker() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = ready(1, &mut host, &port, 9);
    host.take_protocol();
    file_op(
        &mut conn,
        &mut host,
        &port,
        9,
        60,
        open(1, ShareAccess::READ),
    );
    host.take_files();
    conn.files(&mut host, &port, 10, FromFiles::Pending { token: 60 });
    assert!(
        host.take_protocol().is_empty(),
        "only the session the operation is in"
    );
    conn.files(&mut host, &port, 9, FromFiles::Pending { token: 60 });
    assert_eq!(host.take_protocol(), [ToProtocol::Pending { token: 60 }]);
    let notice = tairix_smb::file::lease::LeaseBreak {
        epoch: 2,
        ack_required: true,
        key: [5; 16],
        current: tairix_smb::file::lease::LeaseState::ALL,
        new: tairix_smb::file::lease::LeaseState::READ,
    };
    conn.files(&mut host, &port, 9, FromFiles::Break { notice });
    assert_eq!(
        host.take_protocol(),
        [ToProtocol::LeaseBreak { session: 9, notice }]
    );
    request(&mut conn, &mut host, &port, Request::Cancel { token: 60 });
    assert_eq!(host.take_files(), [(9, ToFiles::Cancel { token: 60 })]);
    request(&mut conn, &mut host, &port, Request::Cancel { token: 61 });
    assert!(
        host.take_files().is_empty(),
        "nothing waits under that token"
    );
}

#[test]
fn a_session_ending_answers_the_handle_breaks_it_owed_and_drops_its_own() {
    let port = FakePort::new();
    let mut host_a = FakeHost::new();
    let mut a = ready(1, &mut host_a, &port, 9);
    let ask = Notice::BreakHandles {
        file: KEY,
        session: 9,
        from: 2,
        ticket: 70,
    };
    a.notice(&mut host_a, &port, ask);
    let relayed = host_a.take_files();
    assert!(matches!(
        relayed[..],
        [(9, ToFiles::BreakHandles { file: KEY, .. })]
    ));
    request(
        &mut a,
        &mut host_a,
        &port,
        Request::SessionClosed { session: 9 },
    );
    let answered: Vec<(ConnKey, Notice)> = core::mem::take(&mut port.posted.borrow_mut());
    assert_eq!(
        answered,
        [(
            2,
            Notice::HandlesBroken {
                ticket: 70,
                conn: 1,
                session: 9
            }
        )],
        "a session gone holds no handle caching"
    );
    a.notice(&mut host_a, &port, ask);
    let answered: Vec<(ConnKey, Notice)> = core::mem::take(&mut port.posted.borrow_mut());
    assert_eq!(
        answered.len(),
        1,
        "an asking for a session not here is answered at once"
    );
}

#[test]
fn a_sharing_violation_within_one_connection_breaks_its_own_sessions_handles_once() {
    let port = FakePort::new();
    let mut host = FakeHost::new();
    let mut conn = ready(1, &mut host, &port, 9);
    assert_eq!(
        opened(&mut conn, &mut host, &port, 9, 30, 1, ShareAccess::READ),
        None
    );
    file_op(
        &mut conn,
        &mut host,
        &port,
        9,
        31,
        open(2, ShareAccess::READ),
    );
    host.take_files();
    let admit = FromFiles::Admit {
        token: 31,
        key: KEY,
        access: Access::READ_DATA.with(Access::WRITE_DATA),
        share: ShareAccess::READ,
        directory: false,
    };
    conn.files(&mut host, &port, 9, admit);
    let asked = host.take_files();
    let [(9, ToFiles::BreakHandles { file: KEY, ticket })] = asked[..] else {
        panic!("{asked:?}");
    };
    assert!(
        port.posted.borrow().is_empty(),
        "no other connection holds the file"
    );
    conn.files(&mut host, &port, 9, FromFiles::HandlesBroken { ticket });
    assert_eq!(
        host.take_files(),
        [(
            9,
            ToFiles::Admitted {
                token: 31,
                result: Err(NtStatus::SHARING_VIOLATION)
            }
        )],
        "judged once more, and no second round"
    );
}

#[test]
fn the_server_is_named_by_its_host_names_first_label() {
    let names = server_names("Desk-01.example.org", []);
    assert_eq!(names.netbios, "DESK-01", "a NetBIOS name keeps its hyphens");
    assert_eq!(names.dns, "Desk-01.local");
    assert_eq!(
        names.targets,
        ["Desk-01", "Desk-01.local", "DESK-01", "Desk-01.example.org"]
    );
    let short = server_names("desk", []);
    assert_eq!(
        short.targets,
        ["desk", "desk.local", "DESK"],
        "no name twice"
    );
    assert_eq!(
        server_names("averyveryverylongname", []).netbios,
        "AVERYVERYVERYLO",
        "fifteen characters at most"
    );
    for unnamed in ["", ".example.org", "de_sk"] {
        let names = server_names(unnamed, []);
        assert_eq!(
            (names.netbios.as_str(), names.dns.as_str()),
            ("TAIRIX", "tairix.local")
        );
    }
}

/// Peers that found this computer under a name a conflict moved it to bind
/// their sign-ins to that name, so the server answers to it too.
#[test]
fn the_server_answers_to_each_name_its_announcement_was_moved_to() {
    let names = server_names("desk", [&b"desk-2"[..], b"DESK-2", b"desk"]);
    assert_eq!(
        names.targets,
        ["desk", "desk.local", "DESK", "desk-2.local"],
        "each once, the name it already has not twice"
    );
    let spn = |name: &str| -> Vec<u8> { name.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    assert!(tairix_smb::server::binds_this_server(
        &spn("cifs/desk-2.local"),
        &names.targets
    ));
    assert!(!tairix_smb::server::binds_this_server(
        &spn("cifs/desk-2.local"),
        &server_names("desk", []).targets
    ));
}
