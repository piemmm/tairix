//! The protocol worker driven through its frames, the test playing the front:
//! a client signs in, connects a tree and writes a file, every request the
//! engine asks crossing as a frame and answered by the engine's test system.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

use tairix_abi::time::{Duration64, Time64};
use tairix_sandbox::proto::ProtoError;
use tairix_sandbox::session::{FrameOut, SessionService, SessionStep};
use tairix_smb::client::{Client, Event, Mechanism, Request as ClientRequest};
use tairix_smb::connection::Body;
use tairix_smb::crypt::NONCE_SEED_LEN;
use tairix_smb::file::create::{Access, CreateOptions, CreateRequest, Disposition, ShareAccess};
use tairix_smb::file::io::WriteRequest;
use tairix_smb::file::lease::{BreakNotice, Lease, LeaseState, LeaseVersion};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::FileAttributes;
use tairix_smb::header::{Address, Command, Flags, Header};
use tairix_smb::negotiate::{Dialect, Offer};
use tairix_smb::ntlm::{NtlmCredential, NtlmInitiator, NtlmInputs};
use tairix_smb::server::memory::{now, CountingEnv, System, PASSWORD, SHARE, USER};
use tairix_smb::server::{Answer, Limits, Names, Request, ServerConfig};
use tairix_smb::status::NtStatus;

use super::{Clock, Protocol};
use crate::frames::{fragment_bytes, fragments, FromProtocol, Reassembly, ToProtocol};

const HOST: &str = "nas.local";

struct TestClock(Cell<i64>);

impl Clock for &TestClock {
    fn uptime(&self) -> Duration64 {
        Duration64::from_secs(self.0.get())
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

fn config() -> ServerConfig {
    ServerConfig {
        server_guid: *b"tairix smbd test",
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

/// The front, played by the test: it carries bytes and answers requests.
struct Front<'c> {
    protocol: Protocol<&'c TestClock>,
    system: System,
    env: CountingEnv,
    client: Client,
    reassembly: Reassembly,
    deadline: Option<Duration64>,
    closed: bool,
    finished: bool,
    /// The session the last file operation came under.
    session: Option<u64>,
}

impl<'c> Front<'c> {
    fn new(clock: &'c TestClock) -> Self {
        let offer = Offer {
            floor: Dialect::Smb300,
            client_guid: [0x11; 16],
            salt: [0x22; 32],
            server_name: String::from(HOST),
        };
        let mut front = Self {
            protocol: Protocol::new(clock),
            system: System::new(),
            env: CountingEnv(5),
            client: Client::new(offer).expect("encodes"),
            reassembly: Reassembly::default(),
            deadline: None,
            closed: false,
            finished: false,
            session: None,
        };
        let start = ToProtocol::Start {
            config: config(),
            uptime: Duration64::from_secs(clock.0.get()),
            wall: Time64::from_secs(1_790_000_000),
            seed: [0x5e; 32],
        };
        front.tell(&start);
        front
    }

    /// Send the worker one frame; act on what it reports.
    fn tell(&mut self, frame: &ToProtocol) {
        let bytes = frame.encode().expect("encodes");
        let mut out = Collected::default();
        for (more, piece) in fragments(&bytes) {
            let fragment = fragment_bytes(more, piece).expect("fits");
            if self.protocol.handle(&fragment, &mut out) == SessionStep::Finished {
                self.finished = true;
            }
        }
        let mut reports = Vec::new();
        for fragment in &out.0 {
            if let Some(frame) = self.reassembly.take(fragment).expect("a fragment") {
                reports.push(FromProtocol::decode(&frame).expect("a frame"));
            }
        }
        for report in reports {
            match report {
                FromProtocol::Send(bytes) => {
                    self.client.receive(&bytes).expect("the client reads it");
                }
                FromProtocol::Request(request) => {
                    if let Request::File { session, .. } = &request {
                        self.session = Some(*session);
                    }
                    for (token, answer) in self
                        .system
                        .respond(request, &mut self.env)
                        .expect("answered")
                    {
                        self.tell(&ToProtocol::Answer { token, answer });
                    }
                }
                FromProtocol::Deadline(deadline) => self.deadline = deadline,
                FromProtocol::WantSeed => self.tell(&ToProtocol::Reseed([7; 32])),
                FromProtocol::Closed => self.closed = true,
            }
        }
    }

    /// Carry the client's bytes until it has nothing more to say.
    fn pump(&mut self) {
        loop {
            let bytes = self.client.take_output();
            if bytes.is_empty() {
                return;
            }
            for chunk in bytes.chunks(crate::frames::CHUNK_MAX) {
                self.tell(&ToProtocol::Received(chunk.to_vec()));
            }
        }
    }

    fn events(&mut self) -> Vec<Event> {
        core::iter::from_fn(|| self.client.next_event()).collect()
    }
}

fn mechanism() -> Mechanism {
    let credential = NtlmCredential::new(USER, "WORKGROUP", PASSWORD).expect("fits");
    let inputs = NtlmInputs {
        client_challenge: [0xcc; 8],
        now: now(),
    };
    Mechanism::Ntlm(NtlmInitiator::new(credential, "cifs/nas.local", inputs).expect("fits"))
}

#[test]
fn a_client_signs_in_and_writes_a_file_through_the_workers_frames() {
    let clock = TestClock(Cell::new(10));
    let mut front = Front::new(&clock);
    assert_eq!(
        front.deadline,
        Some(Duration64::from_secs(10 + 30)),
        "the time it has to sign in"
    );
    front.pump();
    assert_eq!(front.events(), [Event::Negotiated]);
    front
        .client
        .authenticate(mechanism(), [0x3c; NONCE_SEED_LEN], None)
        .expect("starts");
    front.pump();
    assert!(matches!(front.events()[..], [Event::Established { .. }]));
    assert_eq!(front.deadline, None, "signed in in time");
    let ticket = front.client.connect_tree(SHARE).expect("asks");
    front.pump();
    let tree = match front.events().pop() {
        Some(Event::TreeConnected { ticket: t, tree }) if t == ticket => tree,
        other => panic!("{other:?}"),
    };
    let create = CreateRequest {
        path: SharePath::parse("hello.txt").expect("a path"),
        access: Access::READ_DATA.with(Access::WRITE_DATA),
        attributes: FileAttributes::NONE,
        share: ShareAccess::READ,
        disposition: Disposition::Create,
        options: CreateOptions::NON_DIRECTORY_FILE,
        lease: None,
        durable: None,
        maximal_access: false,
        disk_id: false,
    };
    let encode_create = |enc: &mut tairix_smb::wire::Encoder| create.encode(enc);
    let write = WriteRequest {
        offset: 0,
        file_id: tairix_smb::file::NO_FILE,
        write_through: false,
        data: b"over the frames",
    };
    let encode_write = |enc: &mut tairix_smb::wire::Encoder| write.encode(enc);
    let requests = [
        ClientRequest {
            command: Command::Create,
            body: &encode_create as Body<'_>,
            credit_charge: 1,
            flags: Flags::NONE,
        },
        ClientRequest {
            command: Command::Write,
            body: &encode_write,
            credit_charge: 1,
            flags: Flags::RELATED_OPERATIONS,
        },
    ];
    front.client.send(tree.id, &requests).expect("sends");
    front.pump();
    let statuses: Vec<NtStatus> = front
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Response { message, .. } => Some(
                tairix_smb::header::Header::decode(&message)
                    .expect("a header")
                    .status,
            ),
            _ => None,
        })
        .collect();
    assert_eq!(statuses, [NtStatus::SUCCESS, NtStatus::SUCCESS]);
    assert_eq!(
        front.system.share.file("hello.txt"),
        Some(&b"over the frames"[..])
    );
    assert!(!front.closed && !front.finished);
}

#[test]
fn a_client_that_never_signs_in_is_closed_at_its_tick() {
    let clock = TestClock(Cell::new(0));
    let mut front = Front::new(&clock);
    let deadline = front.deadline.expect("a deadline");
    clock.0.set(deadline.secs());
    front.tell(&ToProtocol::Tick(deadline));
    assert!(front.closed, "the worker reported the connection's end");
    assert!(front.finished, "and stopped serving");
}

#[test]
fn a_frame_out_of_order_ends_the_worker() {
    let clock = TestClock(Cell::new(0));
    let mut front = Front::new(&clock);
    front.tell(&ToProtocol::Start {
        config: config(),
        uptime: Duration64::from_secs(0),
        wall: Time64::from_secs(0),
        seed: [0; 32],
    });
    assert!(front.finished, "a second start");
    let mut early = Protocol::new(&clock);
    let tick = ToProtocol::Tick(Duration64::from_secs(1))
        .encode()
        .expect("encodes");
    let fragment = fragment_bytes(false, &tick).expect("fits");
    assert_eq!(
        early.handle(&fragment, &mut Collected::default()),
        SessionStep::Finished,
        "anything before the start"
    );
    assert_eq!(
        early.handle(&[9, 9], &mut Collected::default()),
        SessionStep::Finished,
        "a fragment out of shape"
    );
}

#[test]
fn a_generator_due_fresh_keying_asks_once_and_takes_it() {
    let clock = TestClock(Cell::new(0));
    let mut front = Front::new(&clock);
    let running = front.protocol.running.as_mut().expect("running");
    let mut drawn = alloc::vec![0u8; 1 << 20];
    tairix_rng::rand::RandU64::fill_bytes(&mut running.env.rng, &mut drawn);
    assert!(running.env.rng.perturb_due());
    let mut out = Collected::default();
    assert!(Protocol::<&TestClock>::report(running, &mut out).expect("reports"));
    assert!(running.seed_wanted);
    let wants = out
        .0
        .iter()
        .filter(|fragment| {
            FromProtocol::decode(&fragment[1..]).ok() == Some(FromProtocol::WantSeed)
        })
        .count();
    assert_eq!(wants, 1);
    let mut again = Collected::default();
    Protocol::<&TestClock>::report(running, &mut again).expect("reports");
    assert!(again.0.is_empty(), "asked once");
    front.tell(&ToProtocol::Reseed([3; 32]));
    let running = front.protocol.running.as_ref().expect("running");
    assert!(!running.seed_wanted && !running.env.rng.perturb_due());
}

#[test]
fn a_pending_answer_and_a_lease_break_reach_the_client_through_the_worker() {
    let clock = TestClock(Cell::new(10));
    let mut front = Front::new(&clock);
    front.pump();
    front
        .client
        .authenticate(mechanism(), [0x3c; NONCE_SEED_LEN], None)
        .expect("starts");
    front.pump();
    let ticket = front.client.connect_tree(SHARE).expect("asks");
    front.pump();
    let tree = match front.events().pop() {
        Some(Event::TreeConnected { ticket: t, tree }) if t == ticket => tree,
        other => panic!("{other:?}"),
    };
    front.system.share.put("held.txt", b"h");
    front.system.share.hold_opens(true);
    let create = CreateRequest {
        path: SharePath::parse("held.txt").expect("a path"),
        access: Access::READ_DATA.with(Access::WRITE_DATA),
        attributes: FileAttributes::NONE,
        share: ShareAccess::READ,
        disposition: Disposition::Open,
        options: CreateOptions::NON_DIRECTORY_FILE,
        lease: Some(Lease {
            key: [3; 16],
            state: LeaseState::ALL,
            parent: None,
            epoch: 0,
            breaking: false,
            version: LeaseVersion::One,
        }),
        durable: None,
        maximal_access: false,
        disk_id: false,
    };
    let encode_create = |enc: &mut tairix_smb::wire::Encoder| create.encode(enc);
    let requests = [ClientRequest {
        command: Command::Create,
        body: &encode_create as Body<'_>,
        credit_charge: 1,
        flags: Flags::NONE,
    }];
    front.client.send(tree.id, &requests).expect("sends");
    front.pump();
    let held = front.system.share.held_tokens();
    let [token] = held[..] else {
        panic!("{held:?}");
    };
    front.tell(&ToProtocol::Pending { token });
    assert!(
        front.events().is_empty(),
        "the interim answer is the client's own business"
    );
    front.system.share.hold_opens(false);
    for (token, result) in front.system.share.settled() {
        front.tell(&ToProtocol::Answer {
            token,
            answer: Answer::File(result),
        });
    }
    let answered = front.events();
    let [Event::Response { message, .. }] = &answered[..] else {
        panic!("{answered:?}");
    };
    let header = Header::decode(message).expect("a header");
    assert_eq!(header.status, NtStatus::SUCCESS);
    assert!(
        matches!(header.address, Address::Async { .. }),
        "answered as the request it went pending as"
    );
    let notice = front.system.share.break_lease([3; 16], LeaseState::READ);
    let session = front.session.expect("a session");
    front.tell(&ToProtocol::LeaseBreak { session, notice });
    let told = front.events();
    let [Event::Break { message }] = &told[..] else {
        panic!("{told:?}");
    };
    assert_eq!(BreakNotice::decode(message), Ok(BreakNotice::Lease(notice)));
    assert!(!front.closed && !front.finished);
}
