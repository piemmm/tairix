//! Host tests for the engine, over an in-memory discovery session and an
//! in-memory network-share service.

extern crate std;

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use tairix_abi::discovery_ipc::{Answer, Change, Entry, Membership, Query};
use tairix_abi::net_ipc::{if_name_field, IF_NAME_LEN};
use tairix_abi::netshare_ipc::{
    Connect, NetshareError, Pin, Records, ShareEntry, Shares, SMB_PORT,
};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::Errno;
use tairix_discovery::catalogue::PACE_NS;
use tairix_discovery::walk::Directory;
use tairix_discovery::{DiscoveryError, Waited};
use tairix_help::{HelpSource, SourceError};
use tairix_netshare::credentials::{CredentialsFileError, SignInError, SignInSeam};
use tairix_netshare::Error as ShareError;
use tairix_util::secret::{SecretFileRefusal, SecretRefusal, WipedBuf};

use super::{run, USAGE};
use crate::command::{parse, Command};
use crate::error::SmbtreeError;
use crate::io::{Browser, Lister, Output};

const SECOND: u64 = NANOS_PER_SEC_U64;

fn eth0() -> [u8; IF_NAME_LEN] {
    if_name_field("eth0").expect("a link")
}

fn v4(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
}

/// A computer WS-Discovery names.
struct Found {
    key: u64,
    address: IpAddr,
    name: &'static str,
    membership: Membership<'static>,
}

fn found(key: u64, address: IpAddr, name: &'static str, membership: Membership<'static>) -> Found {
    Found {
        key,
        address,
        name,
        membership,
    }
}

/// What the service rings one wait with.
enum Step {
    /// Computers named.
    Computers(Vec<Found>),
    /// The open request asking this lost its updates.
    Lose(&'static str),
}

/// A discovery session: fresh ids for what is asked, a script the service
/// rings each wait with, and a clock the waits move.
#[derive(Default)]
struct Session {
    next: u32,
    open: Vec<(u32, String)>,
    refusal: Option<DiscoveryError>,
    script: VecDeque<Step>,
    clock: u64,
    waits: Vec<u64>,
}

impl Session {
    fn ringing(script: Vec<Step>) -> Self {
        Self {
            script: script.into(),
            ..Self::default()
        }
    }

    fn id(&self, what: &str) -> u32 {
        self.open
            .iter()
            .find(|(_, asked)| asked == what)
            .map_or_else(
                || panic!("{what} is not open: {:?}", self.open),
                |(id, _)| *id,
            )
    }
}

fn describe(query: &Query<'_>) -> String {
    match query {
        Query::Computers => String::from("computers"),
        Query::Browse { service } => {
            alloc::format!("browse {}", String::from_utf8_lossy(service.name))
        }
        _ => String::from("other"),
    }
}

impl Directory for Session {
    fn start(&mut self, query: &Query<'_>) -> Result<u32, DiscoveryError> {
        if let Some(refused) = self.refusal {
            return Err(refused);
        }
        self.next += 1;
        self.open.push((self.next, describe(query)));
        Ok(self.next)
    }

    fn stop(&mut self, request: u32) -> Result<(), DiscoveryError> {
        self.open.retain(|(id, _)| *id != request);
        Ok(())
    }
}

impl Browser for Session {
    fn wait(
        &mut self,
        until: u64,
        each: &mut dyn FnMut(&Entry<'_>),
    ) -> Result<Waited, DiscoveryError> {
        self.waits.push(until);
        let Some(step) = self.script.pop_front() else {
            self.clock = self.clock.max(until);
            return Ok(Waited::TimedOut);
        };
        match step {
            Step::Computers(computers) => {
                let request = self.id("computers");
                for computer in &computers {
                    each(&Entry::Answer {
                        request,
                        interface: eth0(),
                        change: Change::Added,
                        ttl: 120,
                        answer: Answer::Computer {
                            key: computer.key,
                            address: computer.address,
                            name: computer.name,
                            membership: computer.membership,
                        },
                    });
                }
            }
            Step::Lose(what) => each(&Entry::Lost {
                request: self.id(what),
            }),
        }
        self.clock += 1;
        Ok(Waited::Rung)
    }

    fn now(&self) -> u64 {
        self.clock
    }
}

/// One listing as the network-share service was asked for it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Asked {
    host: String,
    port: u16,
    user: String,
    domain: String,
    password: String,
    special: bool,
}

/// What the service answers one listing with.
#[derive(Clone, Default)]
struct Listing {
    shares: Vec<ShareEntry<'static>>,
    hidden: u32,
    unnamed: u32,
    unlisted: u32,
}

/// The network-share service: an answer for each listing in turn, each
/// asking recorded.
struct Service {
    answers: VecDeque<Result<Listing, ShareError>>,
    answered: Listing,
    asked: Vec<Asked>,
}

impl Service {
    fn answering(answers: Vec<Result<Listing, ShareError>>) -> Self {
        Self {
            answers: answers.into(),
            answered: Listing::default(),
            asked: Vec::new(),
        }
    }
}

impl Lister for Service {
    fn shares(&mut self, connect: Connect<'_>, special: bool) -> Result<Shares<'_>, ShareError> {
        self.asked.push(Asked {
            host: String::from(connect.endpoint.host),
            port: connect.endpoint.port,
            user: String::from(connect.credentials.user),
            domain: String::from(connect.credentials.domain),
            password: String::from(connect.credentials.password.expose()),
            special,
        });
        self.answered = self
            .answers
            .pop_front()
            .unwrap_or(Err(ShareError::Unavailable))?;
        Ok(Shares {
            pin: Pin {
                server_guid: [9; 16],
                address: v4(10),
            },
            hidden: self.answered.hidden,
            unnamed: self.answered.unnamed,
            unlisted: self.answered.unlisted,
            shares: Records::new(&self.answered.shares),
        })
    }
}

/// The program's sign-in: its credentials file, its own account, and what
/// its terminal answers.
struct Terminal {
    own: Result<Option<String>, Errno>,
    file: Result<Vec<u8>, SecretFileRefusal>,
    typed: Result<Vec<u8>, SecretRefusal>,
    prompts: RefCell<Vec<String>>,
    filed: RefCell<Vec<String>>,
}

impl Terminal {
    fn typing() -> Self {
        Self {
            own: Ok(Some(String::from("ada"))),
            file: Err(SecretFileRefusal::Io(Errno::NotFound)),
            typed: Ok(b"typed".to_vec()),
            prompts: RefCell::new(Vec::new()),
            filed: RefCell::new(Vec::new()),
        }
    }
}

impl SignInSeam for Terminal {
    fn credentials_file(&self, path: &str) -> Result<WipedBuf, SecretFileRefusal> {
        self.filed.borrow_mut().push(String::from(path));
        self.file.clone().map(WipedBuf::new)
    }

    fn own_name(&self) -> Result<Option<String>, Errno> {
        self.own.clone()
    }

    fn password(&self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
        self.prompts.borrow_mut().push(String::from(prompt));
        self.typed.clone().map(WipedBuf::new)
    }
}

/// Captures what is written, and each fd-3 record apart.
#[derive(Default)]
struct Recorder {
    bytes: RefCell<Vec<u8>>,
    records: RefCell<Vec<String>>,
}

impl Recorder {
    fn text(&self) -> String {
        String::from_utf8(self.bytes.borrow().clone()).expect("utf-8")
    }

    /// The code of each record, in order.
    fn codes(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| {
                let at = record.find("\"code\":\"").expect("a code") + 8;
                let end = record[at..].find('"').expect("closed") + at;
                String::from(&record[at..end])
            })
            .collect()
    }
}

impl Output for Recorder {
    fn write_all(&self, bytes: &[u8]) -> Result<(), Errno> {
        self.bytes.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }

    fn info(&self, record: &[u8]) {
        self.records
            .borrow_mut()
            .push(String::from_utf8_lossy(record).to_string());
    }
}

/// No bundled help: the short help falls back to the usage lines.
struct NoHelp;

impl HelpSource for NoHelp {
    fn locale_dirs(&self) -> Result<Vec<String>, SourceError> {
        Ok(Vec::new())
    }

    fn read(&self, _locale_dir: &str, _file_name: &str) -> Result<Option<Vec<u8>>, SourceError> {
        Ok(None)
    }
}

/// Run `args`: the outcome, stdout with fd 3, and stderr.
fn ran(
    args: &[&str],
    session: &mut Session,
    service: &mut Service,
    terminal: &Terminal,
) -> (Result<i32, SmbtreeError>, Recorder, String) {
    let (out, err) = (Recorder::default(), Recorder::default());
    let command = parse(args).expect("a valid command");
    let outcome = run(
        command, None, session, service, terminal, &NoHelp, &out, &err,
    );
    let said = err.text();
    (outcome, out, said)
}

fn hosts(script: Vec<Step>) -> (Result<i32, SmbtreeError>, Recorder, Session) {
    hosts_as(&[], script)
}

fn hosts_as(args: &[&str], script: Vec<Step>) -> (Result<i32, SmbtreeError>, Recorder, Session) {
    let mut session = Session::ringing(script);
    let (outcome, out, _) = ran(
        args,
        &mut session,
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
    );
    (outcome, out, session)
}

fn three_hosts() -> Vec<Step> {
    vec![Step::Computers(vec![
        found(1, v4(10), "NAS", Membership::Workgroup("HOME")),
        found(2, v4(11), "PC", Membership::Domain("corp.example")),
        found(3, v4(12), "ALONE", Membership::Unstated),
        found(4, v4(14), "MEDIA", Membership::Workgroup("HOME")),
    ])]
}

#[test]
fn hosts_are_listed_under_the_workgroup_or_domain_each_said() {
    for args in [&[][..], &["-S"]] {
        let (outcome, out, _) = hosts_as(args, three_hosts());
        assert_eq!(outcome, Ok(0));
        assert_eq!(
            out.text(),
            "\t\\\\ALONE\t192.168.1.12\n\
             HOME\n\
             \t\\\\MEDIA\t192.168.1.14\n\
             \t\\\\NAS\t192.168.1.10\n\
             corp.example (domain)\n\
             \t\\\\PC\t192.168.1.11\n",
            "{args:?}"
        );
        assert!(out.codes().is_empty(), "nothing left out");
    }
}

#[test]
fn domains_alone_list_each_workgroup_and_domain_once() {
    let (outcome, out, _) = hosts_as(&["-D"], three_hosts());
    assert_eq!(outcome, Ok(0));
    assert_eq!(out.text(), "HOME\ncorp.example (domain)\n");
}

#[test]
fn a_hosts_name_is_shown_so_nothing_in_it_hides_and_a_mixture_of_scripts_is_marked() {
    let link_local = IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7));
    let (outcome, out, _) = hosts(vec![Step::Computers(vec![
        found(1, link_local, "B\u{0430}ckup", Membership::Unstated),
        found(2, v4(13), "Back\u{200B}up", Membership::Unstated),
    ])]);
    assert_eq!(outcome, Ok(0));
    assert_eq!(
        out.text(),
        "\t\\\\Back\u{FFFD}up\t192.168.1.13\n\
         \t\\\\B\u{0430}ckup\tfe80::7%eth0\t[Name mixes scripts]\n"
    );
}

#[test]
fn a_source_past_its_quota_is_counted_on_fd3() {
    let crowd = (0..6)
        .map(|key| found(key, v4(20), "SAME", Membership::Unstated))
        .collect();
    let (outcome, out, _) = hosts(vec![Step::Computers(crowd)]);
    assert_eq!(outcome, Ok(0));
    assert_eq!(out.text().lines().count(), 4, "{}", out.text());
    assert_eq!(out.codes(), ["net.smb.hosts_omitted"]);
    let record = &out.records.borrow()[0];
    assert!(
        record.contains("2 more from 192.168.1.20 not shown."),
        "{record}"
    );
    assert!(record.contains("\"omitted_count\":2"), "{record}");
}

#[test]
fn a_look_waits_for_its_deadline_and_no_longer() {
    let (outcome, out, session) = hosts(Vec::new());
    assert_eq!(outcome, Ok(0));
    assert!(out.text().is_empty());
    assert_eq!(
        session.waits,
        [5 * SECOND],
        "one wait, parked to the deadline"
    );
}

#[test]
fn a_replacement_waiting_out_its_backoff_is_asked_within_the_look() {
    let (outcome, _, session) = hosts(vec![Step::Lose("computers"), Step::Lose("computers")]);
    assert_eq!(outcome, Ok(0));
    assert_eq!(session.waits[..2], [5 * SECOND, 5 * SECOND]);
    assert_eq!(
        session.waits[2],
        2 + PACE_NS,
        "woken at the pace, not the end of the look"
    );
    assert_eq!(session.waits.last(), Some(&(5 * SECOND)));
}

#[test]
fn no_discovery_fails_the_listing_with_its_reason_at_once() {
    let mut session = Session {
        refusal: Some(DiscoveryError::Unavailable),
        ..Session::default()
    };
    let (outcome, out, _) = ran(
        &[],
        &mut session,
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
    );
    assert_eq!(
        outcome,
        Err(SmbtreeError::Discovery(DiscoveryError::Unavailable)),
        "a listing that cannot look is no empty one"
    );
    assert!(out.text().is_empty());
    assert_eq!(out.codes(), ["net.discovery_unavailable"]);
    assert!(session.waits.is_empty(), "nothing is waited for");
}

#[test]
fn a_call_still_failing_when_the_look_ends_fails_the_browse() {
    let mut session = Session {
        refusal: Some(DiscoveryError::Transport(Errno::DeviceFault)),
        ..Session::default()
    };
    let (outcome, _, _) = ran(
        &[],
        &mut session,
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
    );
    assert_eq!(
        outcome,
        Err(SmbtreeError::Discovery(DiscoveryError::Transport(
            Errno::DeviceFault
        )))
    );
    assert_eq!(
        session.waits,
        [2 * SECOND, 4 * SECOND, 5 * SECOND],
        "asked again at the pace through the look"
    );
}

#[test]
fn a_service_at_its_bounds_leaves_a_listing_said_to_be_short() {
    let mut session = Session {
        refusal: Some(DiscoveryError::Refused(Errno::LimitExceeded)),
        ..Session::default()
    };
    let (outcome, out, _) = ran(
        &[],
        &mut session,
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
    );
    assert_eq!(outcome, Ok(0));
    assert_eq!(out.codes(), ["net.smb.hosts_truncated"]);
}

#[test]
fn a_refused_browse_fails() {
    let mut session = Session {
        refusal: Some(DiscoveryError::Refused(Errno::PermissionDenied)),
        ..Session::default()
    };
    let (outcome, _, _) = ran(
        &[],
        &mut session,
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
    );
    let refused = outcome.expect_err("refused");
    assert_eq!(
        refused,
        SmbtreeError::Discovery(DiscoveryError::Refused(Errno::PermissionDenied))
    );
    assert_eq!(refused.status(), 1);
}

fn share(name: &'static str, remark: &'static str) -> ShareEntry<'static> {
    ShareEntry {
        name,
        special: false,
        remark,
    }
}

fn asked(host: &str, special: bool) -> Asked {
    Asked {
        host: String::from(host),
        port: SMB_PORT,
        user: String::from("ada"),
        domain: String::new(),
        password: String::from("typed"),
        special,
    }
}

#[test]
fn a_hosts_shares_are_listed_under_it_and_what_is_left_out_is_said() {
    let mut service = Service::answering(vec![Ok(Listing {
        shares: vec![
            share("photos", "Holiday pictures"),
            share("music", ""),
            share("odd", "evil\u{1b}[2J"),
        ],
        hidden: 2,
        unnamed: 1,
        unlisted: 3,
    })]);
    let terminal = Terminal::typing();
    let (outcome, out, err) = ran(
        &["office"],
        &mut Session::default(),
        &mut service,
        &terminal,
    );
    assert_eq!(outcome, Ok(0));
    assert_eq!(err, "");
    assert_eq!(
        out.text(),
        "\\\\office\n\
         \t\\\\office\\photos\tHoliday pictures\n\
         \t\\\\office\\music\n\
         \t\\\\office\\odd\tevil\u{FFFD}[2J\n"
    );
    assert_eq!(
        out.codes(),
        [
            "net.smb.special_shares_omitted",
            "net.smb.unnamed_shares_omitted",
            "net.smb.shares_unlisted"
        ]
    );
    assert!(out.records.borrow()[0].contains("Use `smbtree -a office` to show them."));
    assert_eq!(service.asked, [asked("office", false)]);
    assert_eq!(*terminal.prompts.borrow(), ["Password for ada on office: "]);
}

#[test]
fn a_link_local_host_is_written_as_it_is_named_back() {
    let mut service = Service::answering(vec![Ok(Listing {
        shares: vec![share("data", "")],
        hidden: 1,
        ..Listing::default()
    })]);
    let terminal = Terminal::typing();
    let (outcome, out, _) = ran(
        &["[fe80::10%eth0]"],
        &mut Session::default(),
        &mut service,
        &terminal,
    );
    assert_eq!(outcome, Ok(0));
    assert_eq!(
        out.text(),
        "\\\\[fe80::10%eth0]\n\t\\\\[fe80::10%eth0]\\data\n"
    );
    let suggestion = &out.records.borrow()[0];
    assert!(
        suggestion.contains("Use `smbtree -a '[fe80::10%eth0]'` to show them.")
            && suggestion.contains("\"argv\":[\"smbtree\",\"-a\",\"[fe80::10%eth0]\"]"),
        "a suggestion the parser takes back, quoted for a shell: {suggestion}"
    );
    assert_eq!(
        *terminal.prompts.borrow(),
        ["Password for ada on [fe80::10%eth0]: "]
    );
}

#[test]
fn the_special_shares_asked_for_are_not_said_to_be_left_out() {
    let mut service = Service::answering(vec![Ok(Listing {
        hidden: 2,
        ..Listing::default()
    })]);
    let (outcome, out, _) = ran(
        &["-a", "office"],
        &mut Session::default(),
        &mut service,
        &Terminal::typing(),
    );
    assert_eq!(outcome, Ok(0));
    assert!(out.codes().is_empty());
    assert_eq!(service.asked, [asked("office", true)]);
}

/// Each host is asked its own password at a prompt naming it, so no host is
/// sent a response to a password typed for another.
#[test]
fn each_host_is_asked_its_own_password_and_a_host_that_fails_is_said_alone() {
    let mut service = Service::answering(vec![
        Err(ShareError::Refused(NetshareError::Unreachable)),
        Ok(Listing {
            shares: vec![share("data", "")],
            ..Listing::default()
        }),
    ]);
    let terminal = Terminal::typing();
    let (outcome, out, err) = ran(
        &["gone", "nas"],
        &mut Session::default(),
        &mut service,
        &terminal,
    );
    assert_eq!(outcome, Ok(1));
    assert_eq!(out.text(), "\\\\nas\n\t\\\\nas\\data\n");
    let refusal = ShareError::Refused(NetshareError::Unreachable).to_string();
    assert_eq!(err, alloc::format!("smbtree: gone: {refusal}.\n"));
    assert_eq!(
        *terminal.prompts.borrow(),
        ["Password for ada on gone: ", "Password for ada on nas: "]
    );
    assert_eq!(service.asked, [asked("gone", false), asked("nas", false)]);
}

/// A refusal true of every host — no share service, or no network for this
/// program — is said once, and no other host is asked a password for.
///
/// Regression: each host went on to be asked its password, only to be refused
/// the same way.
#[test]
fn a_refusal_true_of_every_host_ends_the_listing() {
    for refusal in [ShareError::Unavailable, ShareError::NotPermitted] {
        let mut service = Service::answering(vec![Err(refusal)]);
        let terminal = Terminal::typing();
        let (outcome, out, err) = ran(
            &["gone", "nas"],
            &mut Session::default(),
            &mut service,
            &terminal,
        );
        assert_eq!(outcome, Ok(1));
        assert_eq!(out.text(), "");
        assert_eq!(err, alloc::format!("smbtree: {refusal}.\n"));
        assert_eq!(*terminal.prompts.borrow(), ["Password for ada on gone: "]);
        assert_eq!(service.asked, [asked("gone", false)]);
    }
}

#[test]
fn a_credentials_file_signs_in_without_a_prompt() {
    let mut service = Service::answering(vec![Ok(Listing::default())]);
    let terminal = Terminal {
        file: Ok(b"username=OFFICE\\bob\npassword=filed\n".to_vec()),
        ..Terminal::typing()
    };
    let (outcome, _, _) = ran(
        &["-A", "/Users/ada/.smb", "-p", "4450", "office"],
        &mut Session::default(),
        &mut service,
        &terminal,
    );
    assert_eq!(outcome, Ok(0));
    assert!(terminal.prompts.borrow().is_empty());
    assert_eq!(*terminal.filed.borrow(), ["/Users/ada/.smb"]);
    assert_eq!(
        service.asked,
        [Asked {
            port: 4450,
            user: String::from("bob"),
            domain: String::from("OFFICE"),
            password: String::from("filed"),
            ..asked("office", false)
        }]
    );
}

#[test]
fn a_sign_in_that_cannot_be_settled_lists_nothing() {
    let refusals: [(Vec<&str>, Terminal, SignInError); 5] = [
        (
            vec!["office"],
            Terminal {
                own: Ok(None),
                ..Terminal::typing()
            },
            SignInError::NoUser,
        ),
        (
            vec!["-U", "OFFICE\\ada", "-W", "HOME", "office"],
            Terminal::typing(),
            SignInError::Domains,
        ),
        (
            vec!["office"],
            Terminal {
                typed: Err(SecretRefusal::Ended),
                ..Terminal::typing()
            },
            SignInError::NoPassword(SecretRefusal::Ended),
        ),
        (
            vec!["-A", "/Users/ada/.smb", "office"],
            Terminal {
                file: Err(SecretFileRefusal::Exposed),
                ..Terminal::typing()
            },
            SignInError::File {
                file: String::from("/Users/ada/.smb"),
                why: CredentialsFileError::Read(SecretFileRefusal::Exposed),
            },
        ),
        (
            vec!["-A", "/Users/ada/.smb", "office"],
            Terminal {
                file: Err(SecretFileRefusal::Unattested(Errno::PermissionDenied)),
                ..Terminal::typing()
            },
            SignInError::File {
                file: String::from("/Users/ada/.smb"),
                why: CredentialsFileError::Read(SecretFileRefusal::Unattested(
                    Errno::PermissionDenied,
                )),
            },
        ),
    ];
    for (args, terminal, refused) in refusals {
        let mut service = Service::answering(Vec::new());
        let refused = SmbtreeError::SignIn(refused);
        let (outcome, out, _) = ran(&args, &mut Session::default(), &mut service, &terminal);
        assert_eq!(outcome, Err(refused), "{args:?}");
        assert!(service.asked.is_empty(), "{args:?}");
        assert!(out.text().is_empty(), "{args:?}");
    }
}

#[test]
fn help_without_a_document_prints_the_usage_lines() {
    let out = Recorder::default();
    let outcome = run(
        Command::Help,
        None,
        &mut Session::default(),
        &mut Service::answering(Vec::new()),
        &Terminal::typing(),
        &NoHelp,
        &out,
        &Recorder::default(),
    );
    assert_eq!(outcome, Ok(0));
    assert_eq!(out.text(), alloc::format!("{USAGE}\n"));
}

/// Every locale's `OPTIONS` documents exactly the switches this parser
/// accepts, read from the bundle's own `Help/` tree.
#[test]
fn help_documents_the_parser_switches() {
    let help_root = alloc::format!("{}/Help", env!("CARGO_MANIFEST_DIR"));
    for locale in tairix_help::REQUIRED_LOCALES {
        let path = alloc::format!("{help_root}/{locale}/smbtree.md");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        for switch in [
            "`-a, --all`",
            "`-S, --servers`",
            "`-D, --domains`",
            "`-t, --timeout <seconds>`",
            "`-U, --user <user>`",
            "`-W, --workgroup <domain>`",
            "`-A, --authentication-file <file>`",
            "`-p, --port <port>`",
            "`-h, -?, --help`",
        ] {
            assert!(
                text.contains(switch),
                "{locale}/smbtree.md must document {switch}"
            );
        }
    }
}

/// The `-a` suggestion lists the same host as the listing did: signed in as
/// it was, on its port, and with `--` before a host that reads as an option.
#[test]
fn the_special_shares_suggestion_repeats_the_sign_in_it_followed() {
    let mut service = Service::answering(vec![Ok(Listing {
        hidden: 1,
        ..Listing::default()
    })]);
    let (outcome, out, _) = ran(
        &[
            "-U",
            "OFFICE\\ada",
            "-W",
            "OFFICE",
            "-A",
            "my creds",
            "-p",
            "4450",
            "--",
            "-nas",
        ],
        &mut Session::default(),
        &mut service,
        &Terminal {
            file: Ok(b"password=filed\n".to_vec()),
            ..Terminal::typing()
        },
    );
    assert_eq!(outcome, Ok(0));
    let record = &out.records.borrow()[0];
    assert!(
        record.contains("1 special share of -nas not shown."),
        "{record}"
    );
    assert!(
        record.contains(
            "Use `smbtree -a -p 4450 -U 'OFFICE\\\\ada' -W OFFICE -A 'my creds' -- -nas` to \
             show them."
        ),
        "{record}"
    );
    assert!(
        record.contains(
            "\"argv\":[\"smbtree\",\"-a\",\"-p\",\"4450\",\"-U\",\"OFFICE\\\\ada\",\
             \"-W\",\"OFFICE\",\"-A\",\"my creds\",\"--\",\"-nas\"]"
        ),
        "{record}"
    );
    let suggested = [
        "-a",
        "-p",
        "4450",
        "-U",
        "OFFICE\\ada",
        "-W",
        "OFFICE",
        "-A",
        "my creds",
        "--",
        "-nas",
    ];
    assert!(
        matches!(parse(&suggested), Ok(Command::Shares(ask)) if ask.special),
        "the parser takes it back"
    );
}
