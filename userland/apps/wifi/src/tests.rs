//! Host tests for `wifi`: the command line, and each command against a
//! wireless service in memory that reads every request as `wland` does.

extern crate std;

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::if_name_field;
use tairix_abi::reply::{encode_page_reply, encode_status_reply};
use tairix_abi::wlan::{
    encode_access_reply, encode_join_reply, AskedJoin, Band, BandSet, Channel, ChannelWidth,
    IfName, JoinFailure, JoinFlags, JoinOutcome, Listing, NetworkKey, SecurityClass,
    SecurityFamily, Ssid, WlanAccess, WlanInterfaceRecord, WlanKnownRecord, WlanLink,
    WlanNetworkRecord, WlanRequest, WlanState, WlanStatus, JOIN_SETTLE_NS,
};
use tairix_abi::Errno;
use tairix_help::{HelpSource, SourceError};
use tairix_util::getopt::Refusal;
use tairix_util::output::Output;
use tairix_util::secret::{SecretFileRefusal, SecretRefusal, WipedBuf};
use tairix_wlanclient::{Client, Transport, WlanError};

use super::{
    parse, passphrase_line, run, Command, Connect, Failure, Named, Notices, PassphraseFileError,
    Seams, Secrets, UsageError, USAGE,
};

fn iface(name: &str) -> IfName {
    if_name_field(name).unwrap()
}

fn ssid(name: &[u8]) -> Ssid {
    Ssid::new(name).unwrap()
}

fn key(name: &[u8], family: SecurityFamily) -> NetworkKey {
    NetworkKey {
        ssid: ssid(name),
        family,
    }
}

fn named(name: &[u8]) -> Named {
    Named {
        ssid: ssid(name),
        open: false,
    }
}

fn nearby(name: &[u8], security: SecurityClass, signal_dbm: i8) -> WlanNetworkRecord {
    WlanNetworkRecord {
        ssid: ssid(name),
        security,
        signal_dbm,
        quality: 70,
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        bss_count: 1,
        known: false,
        connected: false,
    }
}

fn remembered(name: &[u8], family: SecurityFamily) -> WlanKnownRecord {
    WlanKnownRecord {
        network: key(name, family),
        autojoin: true,
        hidden: false,
        private: true,
    }
}

fn link(network: NetworkKey, security: SecurityClass) -> WlanLink {
    WlanLink {
        network,
        security,
        bssid: MacAddress::new([0x02, 0xaa, 0, 0, 0, 1]),
        channel: Channel::new(Band::Ghz5, 36).unwrap(),
        width: ChannelWidth::Mhz80,
        signal_dbm: -52,
        quality: 88,
        tx_rate_kbps: 866_700,
        private: true,
        address: MacAddress::new([0x06, 1, 2, 3, 4, 5]),
        since_ns: 1,
    }
}

/// How the service settles a join or a scan while the client waits.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Settles {
    /// At the first wait.
    AtOnce,
    /// Never, until the client's bound runs out.
    Never,
    /// The join fails thus.
    Failing(JoinFailure, u16),
    /// Another join takes its place.
    Superseded,
    /// The radio turns off.
    RadioOff,
}

/// One radio in the service.
struct Radio {
    status: WlanStatus,
    bands: BandSet,
}

/// The wireless service in memory.
struct World {
    radios: Vec<Radio>,
    networks: Vec<WlanNetworkRecord>,
    /// The networks the next scan finds, when it finds others.
    found: Option<Vec<WlanNetworkRecord>>,
    known: Vec<WlanKnownRecord>,
    refuse: Option<Errno>,
    unreachable: Option<Errno>,
    settles: Settles,
    scan_pending: bool,
    join_pending: Option<(usize, NetworkKey)>,
    joins: Vec<(NetworkKey, JoinFlags, String)>,
    forgotten: Vec<NetworkKey>,
    changed: Vec<(NetworkKey, &'static str, bool)>,
    powers: Vec<(IfName, bool)>,
    disconnects: Vec<IfName>,
    scans_asked: usize,
    now: u64,
    waits: usize,
}

impl World {
    fn with_radios(names: &[&str]) -> Self {
        let radios = names
            .iter()
            .map(|name| Radio {
                status: WlanStatus {
                    iface: iface(name),
                    radio: true,
                    state: WlanState::Idle,
                    attempt: 0,
                    outcome: JoinOutcome::None,
                    failure: JoinFailure::None,
                    failure_code: 0,
                    link: None,
                    scans: 3,
                    asked: tairix_abi::wlan::AskedJoin::NONE,
                },
                bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
            })
            .collect();
        Self {
            radios,
            networks: Vec::new(),
            found: None,
            known: Vec::new(),
            refuse: None,
            unreachable: None,
            settles: Settles::AtOnce,
            scan_pending: false,
            join_pending: None,
            joins: Vec::new(),
            forgotten: Vec::new(),
            changed: Vec::new(),
            powers: Vec::new(),
            disconnects: Vec::new(),
            scans_asked: 0,
            now: 1_000,
            waits: 0,
        }
    }

    fn new() -> Self {
        Self::with_radios(&["wlan0"])
    }

    fn radio(&mut self, name: &IfName) -> Option<&mut Radio> {
        self.radios
            .iter_mut()
            .find(|radio| radio.status.iface == *name)
    }

    /// What the service has done by the time the notice moves.
    fn settle(&mut self, deadline_ns: u64) {
        self.waits += 1;
        if self.settles == Settles::Never {
            self.now = deadline_ns;
            return;
        }
        self.now += 1_000;
        if self.settles == Settles::RadioOff {
            for radio in &mut self.radios {
                radio.status.radio = false;
                radio.status.state = WlanState::Off;
            }
            return;
        }
        if core::mem::take(&mut self.scan_pending) {
            if let Some(found) = self.found.take() {
                self.networks = found;
            }
            for radio in &mut self.radios {
                radio.status.scans += 1;
            }
        }
        if let Some((at, network)) = self.join_pending.take() {
            let status = &mut self.radios[at].status;
            match self.settles {
                Settles::AtOnce => {
                    status.state = WlanState::Connected;
                    status.outcome = JoinOutcome::Connected;
                    status.link = Some(link(network, SecurityClass::Wpa2Personal));
                    status.asked.outcome = JoinOutcome::Connected;
                }
                Settles::Failing(failure, code) => {
                    status.state = WlanState::Idle;
                    status.outcome = JoinOutcome::Failed;
                    status.failure = failure;
                    status.failure_code = code;
                    status.asked = AskedJoin {
                        attempt: status.attempt,
                        outcome: JoinOutcome::Failed,
                        failure,
                        code,
                    };
                }
                // Another caller's join takes the radio.
                Settles::Superseded => {
                    status.attempt += 1;
                    status.asked.attempt = status.attempt;
                }
                Settles::Never | Settles::RadioOff => {}
            }
        }
    }

    /// A listing's one reply, or `None` for a request that lists nothing.
    fn listing(&self, request: &WlanRequest<'_>, reply: &mut [u8]) -> Option<usize> {
        Some(match *request {
            WlanRequest::Interfaces => {
                let records: Vec<[u8; WlanInterfaceRecord::WIRE_LEN]> = self
                    .radios
                    .iter()
                    .map(|radio| {
                        WlanInterfaceRecord {
                            status: radio.status,
                            bands: radio.bands,
                            permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
                        }
                        .to_le_bytes()
                    })
                    .collect();
                encode_page_reply(&records, Listing::INTERFACES.most, reply).unwrap()
            }
            WlanRequest::Networks { .. } => {
                let records: Vec<[u8; WlanNetworkRecord::WIRE_LEN]> = self
                    .networks
                    .iter()
                    .map(WlanNetworkRecord::to_le_bytes)
                    .collect();
                encode_page_reply(&records, Listing::NETWORKS.most, reply).unwrap()
            }
            WlanRequest::Known => {
                let records: Vec<[u8; WlanKnownRecord::WIRE_LEN]> = self
                    .known
                    .iter()
                    .map(WlanKnownRecord::to_le_bytes)
                    .collect();
                encode_page_reply(&records, Listing::KNOWN.most, reply).unwrap()
            }
            _ => return None,
        })
    }

    fn answer(&mut self, request: &WlanRequest<'_>, reply: &mut [u8]) -> usize {
        let written = |frame: &[u8], reply: &mut [u8]| {
            reply[..frame.len()].copy_from_slice(frame);
            frame.len()
        };
        if let Some(errno) = self.refuse {
            return written(&encode_status_reply(Err(errno)), reply);
        }
        if let Some(len) = self.listing(request, reply) {
            return len;
        }
        let ok = || encode_status_reply(Ok(()));
        let refused = |errno| encode_status_reply(Err(errno));
        match *request {
            WlanRequest::Access => written(&encode_access_reply(WlanAccess::Control), reply),
            WlanRequest::Status { iface } => match self.radio(&iface) {
                Some(radio) => written(&radio.status.encode_reply(), reply),
                None => written(&refused(Errno::NotFound), reply),
            },
            WlanRequest::Scan { iface } => {
                let Some(radio) = self.radio(&iface) else {
                    return written(&refused(Errno::NotFound), reply);
                };
                if !radio.status.radio {
                    return written(&refused(Errno::DeviceOffline), reply);
                }
                self.scans_asked += 1;
                self.scan_pending = true;
                written(&ok(), reply)
            }
            WlanRequest::Join(join) => {
                let Some(at) = self
                    .radios
                    .iter()
                    .position(|radio| radio.status.iface == join.iface)
                else {
                    return written(&encode_join_reply(Err(Errno::NotFound)), reply);
                };
                self.joins.push((
                    join.network,
                    join.flags,
                    String::from(join.passphrase.expose()),
                ));
                let status = &mut self.radios[at].status;
                status.attempt += 1;
                status.state = WlanState::Joining;
                status.outcome = JoinOutcome::Joining;
                status.failure = JoinFailure::None;
                status.asked = AskedJoin {
                    attempt: status.attempt,
                    outcome: JoinOutcome::Joining,
                    failure: JoinFailure::None,
                    code: 0,
                };
                self.join_pending = Some((at, join.network));
                written(&encode_join_reply(Ok(status.attempt)), reply)
            }
            WlanRequest::Disconnect { iface } => {
                self.disconnects.push(iface);
                written(&ok(), reply)
            }
            WlanRequest::Forget { network } => {
                self.forgotten.push(network);
                written(&ok(), reply)
            }
            WlanRequest::SetAutojoin { network, on } => {
                self.changed.push((network, "autojoin", on));
                written(&ok(), reply)
            }
            WlanRequest::SetPrivate { network, on } => {
                self.changed.push((network, "private", on));
                written(&ok(), reply)
            }
            WlanRequest::SetRadio { iface, on } => {
                self.powers.push((iface, on));
                written(&ok(), reply)
            }
            WlanRequest::Interfaces | WlanRequest::Networks { .. } | WlanRequest::Known => {
                written(&refused(Errno::OutOfRange), reply)
            }
        }
    }
}

/// The world, shared by the transport and the notice the client waits on.
#[derive(Clone)]
struct Shared(Rc<RefCell<World>>);

impl Transport for Shared {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let mut world = self.0.borrow_mut();
        if let Some(errno) = world.unreachable {
            return Err(errno);
        }
        let request = WlanRequest::decode(request).expect("the client sends what wland reads");
        Ok(world.answer(&request, reply))
    }
}

impl Notices for Shared {
    fn now(&self) -> u64 {
        self.0.borrow().now
    }

    fn wait(&mut self, deadline_ns: u64) -> Result<(), Errno> {
        self.0.borrow_mut().settle(deadline_ns);
        Ok(())
    }
}

/// The terminal and the files: what is typed, and what each file holds.
#[derive(Default)]
struct Terminal {
    typed: Option<Result<Vec<u8>, SecretRefusal>>,
    file: Option<Result<Vec<u8>, SecretFileRefusal>>,
    prompts: Vec<String>,
    files: Vec<String>,
}

impl Secrets for Terminal {
    fn ask(&mut self, prompt: &str) -> Result<WipedBuf, SecretRefusal> {
        self.prompts.push(String::from(prompt));
        self.typed
            .clone()
            .expect("asked only where a test types")
            .map(WipedBuf::new)
    }

    fn file(&mut self, path: &str) -> Result<WipedBuf, SecretFileRefusal> {
        self.files.push(String::from(path));
        self.file
            .clone()
            .expect("read only where a test files")
            .map(WipedBuf::new)
    }
}

/// No help tree: the short help falls back to the usage.
struct NoHelp;

impl HelpSource for NoHelp {
    fn locale_dirs(&self) -> Result<Vec<String>, SourceError> {
        Ok(Vec::new())
    }

    fn read(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, SourceError> {
        Ok(None)
    }
}

/// Standard output's lines and the advisory records.
#[derive(Default)]
struct Captured {
    out: RefCell<Vec<u8>>,
    records: RefCell<Vec<String>>,
}

impl Output for Captured {
    fn write_all(&self, bytes: &[u8]) -> Result<(), Errno> {
        self.out.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }

    fn info(&self, record: &[u8]) {
        self.records
            .borrow_mut()
            .push(String::from_utf8(record.to_vec()).unwrap());
    }
}

impl Captured {
    fn lines(&self) -> Vec<String> {
        String::from_utf8(self.out.borrow().clone())
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    fn codes(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| {
                let at = record.find("\"code\":\"").unwrap() + 8;
                String::from(record[at..].split('"').next().unwrap())
            })
            .collect()
    }
}

/// `command` run against `world` and `terminal`.
fn ran(
    world: World,
    terminal: &mut Terminal,
    command: Command,
) -> (Result<(), Failure>, World, Captured) {
    let shared = Shared(Rc::new(RefCell::new(world)));
    let out = Captured::default();
    let mut notices = shared.clone();
    let mut client = Client::new(shared.clone());
    let result = run(
        command,
        None,
        &mut Seams {
            client: &mut client,
            notices: &mut notices,
            secrets: terminal,
            help: &NoHelp,
            out: &out,
        },
    );
    drop(client);
    drop(notices);
    let world = Rc::try_unwrap(shared.0).ok().unwrap().into_inner();
    (result, world, out)
}

fn connect(network: &[u8]) -> Connect {
    Connect {
        iface: None,
        network: named(network),
        hidden: false,
        save: true,
        autojoin: true,
        private: None,
        passphrase_file: None,
    }
}

#[test]
fn a_bare_invocation_shows_the_status_and_each_command_takes_its_operands() {
    assert_eq!(parse(&[]), Ok(Command::Status { iface: None }));
    assert_eq!(
        parse(&["-i", "wlan1"]),
        Ok(Command::Status {
            iface: Some(iface("wlan1"))
        })
    );
    assert_eq!(
        parse(&["scan", "--interface=wlan0"]),
        Ok(Command::Scan {
            iface: Some(iface("wlan0"))
        })
    );
    assert_eq!(parse(&["list"]), Ok(Command::List { iface: None }));
    assert_eq!(parse(&["known"]), Ok(Command::Known));
    assert_eq!(
        parse(&["forget", "home"]),
        Ok(Command::Forget(named(b"home")))
    );
    assert_eq!(
        parse(&["forget", "--open", "cafe"]),
        Ok(Command::Forget(Named {
            ssid: ssid(b"cafe"),
            open: true
        }))
    );
    assert_eq!(
        parse(&["autojoin", "home", "off"]),
        Ok(Command::Autojoin(named(b"home"), false))
    );
    assert_eq!(
        parse(&["private", "home", "on"]),
        Ok(Command::Private(named(b"home"), true))
    );
    assert_eq!(
        parse(&["radio"]),
        Ok(Command::Radio {
            iface: None,
            on: None
        })
    );
    assert_eq!(
        parse(&["radio", "off", "-i", "wlan0"]),
        Ok(Command::Radio {
            iface: Some(iface("wlan0")),
            on: Some(false)
        })
    );
    assert_eq!(
        parse(&["connect", "home"]),
        Ok(Command::Connect(connect(b"home")))
    );
    assert_eq!(
        parse(&[
            "connect",
            "--hidden",
            "--no-save",
            "--no-autojoin",
            "--hardware-address",
            "--passphrase-file",
            "/Users/ada/home.pass",
            "my\\x20home",
        ]),
        Ok(Command::Connect(Connect {
            hidden: true,
            save: false,
            autojoin: false,
            private: Some(false),
            passphrase_file: Some(String::from("/Users/ada/home.pass")),
            ..connect(b"my home")
        }))
    );
    assert_eq!(
        parse(&["connect", "--private", "home"]),
        Ok(Command::Connect(Connect {
            private: Some(true),
            ..connect(b"home")
        }))
    );
}

#[test]
fn a_malformed_command_line_says_what_is_wrong_with_it() {
    let refused = |args: &[&str]| parse(args).expect_err("refused").to_string();
    assert_eq!(refused(&["frob"]), "unknown command 'frob'");
    assert_eq!(refused(&["connect"]), "missing a network");
    assert_eq!(refused(&["autojoin", "home"]), "missing on or off");
    assert_eq!(refused(&["known", "extra"]), "extra operand 'extra'");
    assert_eq!(refused(&["radio", "maybe"]), "'maybe': say on or off");
    assert!(refused(&["status", "-i", "Wlan0"]).starts_with("'Wlan0': an interface"));
    assert!(refused(&["forget", "a\\q"]).starts_with("'a\\q': a network name"));
    assert!(refused(&["forget", &"x".repeat(33)]).contains("1 to 32 octets"));
    assert_eq!(
        parse(&["connect", "--private", "--hardware-address", "home"]),
        Err(UsageError::Addresses)
    );
    // An option another command takes is refused as getopt words it.
    assert_eq!(
        refused(&["status", "--open"]),
        "unrecognized option '--open'"
    );
    assert_eq!(refused(&["known", "-i", "wlan0"]), "invalid option -- 'i'");
    assert_eq!(
        refused(&["forget", "--hidden", "home"]),
        "unrecognized option '--hidden'"
    );
    assert_eq!(
        parse(&["--frob"]),
        Err(UsageError::Option(Refusal::UnknownLong(String::from(
            "--frob"
        ))))
    );
}

#[test]
fn the_status_shows_the_connection_and_a_join_that_failed() {
    let mut world = World::with_radios(&["wlan0", "wlan1"]);
    let home = key(b"home", SecurityFamily::Personal);
    let joined = &mut world.radios[0].status;
    joined.state = WlanState::Connected;
    joined.outcome = JoinOutcome::Connected;
    joined.link = Some(link(home, SecurityClass::Wpa3Personal));
    let failed = &mut world.radios[1].status;
    failed.outcome = JoinOutcome::Failed;
    failed.failure = JoinFailure::Refused;
    failed.failure_code = 17;
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::Status { iface: None },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(
        out.lines(),
        [
            "wlan0: connected",
            "  network:      home",
            "  security:     wpa3-personal",
            "  signal:       -52 dBm (88%)",
            "  channel:      36 (5GHz, 80 MHz)",
            "  access point: 02:aa:00:00:00:01",
            "  address:      06:01:02:03:04:05 (private)",
            "  rate:         866.7 Mbit/s",
            "wlan1: idle",
            "  last join:    the network refused the connection (code 17)",
        ]
    );
    assert!(out.codes().is_empty());
}

#[test]
fn the_networks_in_range_are_listed_strongest_marked_and_names_escaped() {
    let mut world = World::new();
    let mut home = nearby(b"home", SecurityClass::Wpa3Transition, -50);
    home.connected = true;
    let mut work = nearby(b"work", SecurityClass::Wpa2Personal, -61);
    work.known = true;
    world.networks = vec![
        home,
        work,
        nearby(b"caf\xc3\xa9 \x01", SecurityClass::Open, -80),
    ];
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::List { iface: None },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(
        out.lines(),
        [
            "    SIGNAL  QUALITY  SECURITY         BANDS             NETWORK",
            "*   -50     70%      wpa3-transition  2.4GHz,5GHz       home",
            "+   -61     70%      wpa2-personal    2.4GHz,5GHz       work",
            "    -80     70%      open             2.4GHz,5GHz       café \\x01",
        ]
    );
    assert_eq!(out.codes(), ["wifi.ssid_escaped"]);
}

/// A name mixing scripts is marked `!` beside the joined or remembered mark,
/// and edge spaces are escaped, so neither passes for the name it imitates.
#[test]
fn a_name_that_may_pass_for_another_is_marked() {
    let mut world = World::new();
    let mut twin = nearby("h\u{043e}me".as_bytes(), SecurityClass::Wpa2Personal, -40);
    twin.known = true;
    world.networks = vec![twin, nearby(b"home ", SecurityClass::Wpa2Personal, -45)];
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::List { iface: None },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(
        out.lines()[1..],
        [
            "+!  -40     70%      wpa2-personal    2.4GHz,5GHz       h\u{043e}me",
            "    -45     70%      wpa2-personal    2.4GHz,5GHz       home\\x20",
        ]
    );
}

/// Regression: the command listed networks in the service's order while the
/// desktop and Settings listed them in another, so one machine's networks
/// read differently from surface to surface.
#[test]
fn the_networks_are_listed_in_the_order_every_surface_lists_them() {
    let mut world = World::new();
    world.networks = vec![
        nearby(b"office", SecurityClass::Enterprise, -40),
        nearby(b"cafe", SecurityClass::Open, -70),
    ];
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::List { iface: None },
    );
    assert_eq!(result, Ok(()));
    let lines = out.lines();
    let names: Vec<&str> = lines
        .iter()
        .skip(1)
        .filter_map(|line| line.split_whitespace().last())
        .collect();
    assert_eq!(names, ["cafe", "office"], "one this computer joins first");
}

#[test]
fn a_scan_waits_for_a_scan_to_finish_then_lists_what_it_found() {
    let mut world = World::new();
    world.found = Some(vec![nearby(b"home", SecurityClass::Wpa2Personal, -55)]);
    let (result, world, out) = ran(
        world,
        &mut Terminal::default(),
        Command::Scan { iface: None },
    );
    assert_eq!(result, Ok(()));
    assert_eq!((world.scans_asked, world.waits), (1, 1));
    assert_eq!(out.lines().len(), 2);
    assert!(out.lines()[1].ends_with("home"));
}

#[test]
fn a_scan_the_radio_cannot_make_says_why_and_how_to_turn_it_on() {
    let mut world = World::new();
    world.radios[0].status.radio = false;
    world.radios[0].status.state = WlanState::Off;
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::Scan { iface: None },
    );
    let failure = result.expect_err("refused");
    assert_eq!(failure.to_string(), "wlan0: the Wi-Fi radio is off");
    assert_eq!(out.codes(), ["wifi.radio_off"]);
    assert!(out.records.borrow()[0].contains("[\"wifi\",\"radio\",\"on\",\"-i\",\"wlan0\"]"));

    let mut world = World::new();
    world.settles = Settles::RadioOff;
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::Scan { iface: None },
    );
    assert_eq!(
        result,
        Err(Failure::Service {
            about: String::from("wlan0"),
            error: WlanError::Refused(Errno::DeviceOffline)
        }),
        "the radio turned off while the scan was awaited"
    );
    assert_eq!(out.codes(), ["wifi.radio_off"]);

    let mut world = World::new();
    world.settles = Settles::Never;
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Scan { iface: None },
    );
    assert_eq!(result, Err(Failure::ScanUnsettled(iface("wlan0"))));
    assert_eq!(world.waits, 1, "one wait reaches the bound");
}

#[test]
fn joining_a_secured_network_asks_its_passphrase_and_says_how_it_ended() {
    let mut world = World::new();
    world.networks = vec![nearby(b"home", SecurityClass::Wpa2Personal, -55)];
    let mut terminal = Terminal {
        typed: Some(Ok(b"correct horse".to_vec())),
        ..Terminal::default()
    };
    let (result, world, out) = ran(world, &mut terminal, Command::Connect(connect(b"home")));
    assert_eq!(result, Ok(()));
    assert_eq!(terminal.prompts, ["Passphrase for home: "]);
    let (network, flags, passphrase) = &world.joins[0];
    assert_eq!(*network, key(b"home", SecurityFamily::Personal));
    assert_eq!(*flags, JoinFlags::SAVE.with(JoinFlags::AUTOJOIN));
    assert_eq!(passphrase, "correct horse");
    assert_eq!(out.lines(), ["wlan0: connected to home"]);
}

#[test]
fn a_passphrase_comes_from_a_file_of_one_line_only_its_owner_may_read() {
    let mut world = World::new();
    world.networks = vec![nearby(b"home", SecurityClass::Wpa2Personal, -55)];
    let mut terminal = Terminal {
        file: Some(Ok(b"correct horse\r\n".to_vec())),
        ..Terminal::default()
    };
    let command = Command::Connect(Connect {
        passphrase_file: Some(String::from("/Users/ada/home.pass")),
        private: Some(true),
        ..connect(b"home")
    });
    let (result, world, _) = ran(world, &mut terminal, command.clone());
    assert_eq!(result, Ok(()));
    assert!(terminal.prompts.is_empty());
    assert_eq!(terminal.files, ["/Users/ada/home.pass"]);
    let (_, flags, passphrase) = &world.joins[0];
    assert!(flags.contains(JoinFlags::PRIVATE));
    assert_eq!(passphrase, "correct horse");

    for (file, why) in [
        (
            Err(SecretFileRefusal::Exposed),
            PassphraseFileError::Read(SecretFileRefusal::Exposed),
        ),
        (Ok(b"one\ntwo\n".to_vec()), PassphraseFileError::Lines),
        (Ok(b"\n".to_vec()), PassphraseFileError::Empty),
        (Ok(vec![0xff, 0xfe]), PassphraseFileError::NotText),
    ] {
        let mut world = World::new();
        world.networks = vec![nearby(b"home", SecurityClass::Wpa2Personal, -55)];
        let mut terminal = Terminal {
            file: Some(file),
            ..Terminal::default()
        };
        let (result, world, _) = ran(world, &mut terminal, command.clone());
        assert_eq!(
            result,
            Err(Failure::PassphraseFile(
                String::from("/Users/ada/home.pass"),
                why
            ))
        );
        assert!(world.joins.is_empty(), "nothing is sent for {why:?}");
    }
}

#[test]
fn an_open_or_remembered_network_is_joined_without_asking() {
    let mut world = World::new();
    world.networks = vec![nearby(b"cafe", SecurityClass::Open, -70)];
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"cafe")),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(world.joins[0].0, key(b"cafe", SecurityFamily::Open));
    assert_eq!(world.joins[0].2, "");

    let mut world = World::new();
    world.known = vec![remembered(b"home", SecurityFamily::Personal)];
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(result, Ok(()), "out of sight but remembered");
    assert_eq!(world.scans_asked, 0, "the service looks for it itself");
    assert_eq!(world.joins[0].2, "");

    let mut world = World::new();
    world.networks = vec![nearby(b"cafe", SecurityClass::Open, -70)];
    let mut terminal = Terminal {
        file: Some(Ok(b"secret\n".to_vec())),
        ..Terminal::default()
    };
    let command = Command::Connect(Connect {
        passphrase_file: Some(String::from("/p")),
        ..connect(b"cafe")
    });
    let (result, _, _) = ran(world, &mut terminal, command);
    assert_eq!(result, Err(Failure::OpenTakesNoPassphrase(ssid(b"cafe"))));
}

#[test]
fn a_network_out_of_sight_is_scanned_for_once_then_refused() {
    let mut world = World::new();
    world.found = Some(vec![nearby(b"home", SecurityClass::Open, -60)]);
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(result, Ok(()), "found by the scan it asked for");
    assert_eq!(world.scans_asked, 1);

    let (result, world, _) = ran(
        World::new(),
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(result, Err(Failure::NotInRange(named(b"home"))));
    assert_eq!(world.scans_asked, 1);
    assert!(result.unwrap_err().to_string().contains("--hidden"));
}

#[test]
fn a_hidden_network_is_joined_by_the_family_the_command_line_names() {
    let command = |open| {
        Command::Connect(Connect {
            hidden: true,
            network: Named {
                ssid: ssid(b"attic"),
                open,
            },
            ..connect(b"attic")
        })
    };
    let (result, world, _) = ran(World::new(), &mut Terminal::default(), command(true));
    assert_eq!(result, Ok(()));
    assert_eq!(world.joins[0].0, key(b"attic", SecurityFamily::Open));
    assert!(world.joins[0].1.contains(JoinFlags::HIDDEN));
    let mut terminal = Terminal {
        typed: Some(Ok(b"up the ladder".to_vec())),
        ..Terminal::default()
    };
    let (result, world, _) = ran(World::new(), &mut terminal, command(false));
    assert_eq!(result, Ok(()));
    assert_eq!(world.joins[0].0, key(b"attic", SecurityFamily::Personal));
    assert_eq!(world.scans_asked, 0);
}

#[test]
fn the_secured_namesake_is_joined_unless_the_open_one_is_asked_for() {
    let mut world = World::new();
    world.networks = vec![
        nearby(b"cafe", SecurityClass::Open, -50),
        nearby(b"cafe", SecurityClass::Wpa2Personal, -60),
    ];
    let mut terminal = Terminal {
        typed: Some(Ok(b"espresso".to_vec())),
        ..Terminal::default()
    };
    let (result, world, out) = ran(world, &mut terminal, Command::Connect(connect(b"cafe")));
    assert_eq!(result, Ok(()));
    assert_eq!(world.joins[0].0, key(b"cafe", SecurityFamily::Personal));
    assert_eq!(out.codes(), ["wifi.open_namesake"]);
}

#[test]
fn a_network_this_computer_does_not_join_is_refused_with_its_reason() {
    let mut world = World::new();
    world.networks = vec![nearby(b"corp", SecurityClass::Enterprise, -40)];
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"corp")),
    );
    let failure = result.expect_err("refused");
    assert!(failure.to_string().contains("802.1X"), "{failure}");
    assert!(world.joins.is_empty());
}

#[test]
fn a_failed_join_says_why_and_a_refused_remembered_passphrase_suggests_forgetting_it() {
    let mut world = World::new();
    world.known = vec![remembered(b"home", SecurityFamily::Personal)];
    world.settles = Settles::Failing(JoinFailure::WrongPassphrase, 0);
    let (result, _, out) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(
        result.map_err(|failure| failure.to_string()),
        Err(String::from("home: the passphrase is not this network's"))
    );
    assert_eq!(out.codes(), ["wifi.remembered_passphrase_refused"]);

    let mut world = World::new();
    world.networks = vec![nearby(b"home", SecurityClass::Open, -60)];
    world.settles = Settles::Failing(JoinFailure::Refused, 17);
    let (result, _, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "home: the network refused the connection (code 17)"
    );

    let mut world = World::new();
    world.networks = vec![nearby(b"home", SecurityClass::Open, -60)];
    world.settles = Settles::Superseded;
    let (result, _, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "home: another request took its place"
    );
}

#[test]
fn a_join_still_under_way_at_its_bound_is_said_so() {
    let mut world = World::new();
    world.networks = vec![nearby(b"home", SecurityClass::Open, -60)];
    world.settles = Settles::Never;
    let started = world.now;
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Connect(connect(b"home")),
    );
    assert_eq!(result, Err(Failure::JoinUnsettled(ssid(b"home"))));
    assert_eq!(world.now, started + JOIN_SETTLE_NS);
}

#[test]
fn a_remembered_network_is_changed_by_its_name_secured_first() {
    let mut world = World::new();
    world.known = vec![
        remembered(b"cafe", SecurityFamily::Open),
        remembered(b"cafe", SecurityFamily::Personal),
    ];
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Forget(named(b"cafe")),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(world.forgotten, [key(b"cafe", SecurityFamily::Personal)]);

    let mut world = World::new();
    world.known = vec![remembered(b"cafe", SecurityFamily::Open)];
    let open = Named {
        ssid: ssid(b"cafe"),
        open: true,
    };
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Autojoin(open, false),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(
        world.changed,
        [(key(b"cafe", SecurityFamily::Open), "autojoin", false)]
    );

    let (result, world, _) = ran(
        World::new(),
        &mut Terminal::default(),
        Command::Private(named(b"home"), true),
    );
    assert_eq!(result, Err(Failure::NotRemembered(named(b"home"))));
    assert!(world.changed.is_empty());
}

#[test]
fn the_remembered_networks_are_listed_with_their_settings() {
    let mut world = World::new();
    let mut attic = remembered(b"attic", SecurityFamily::Personal);
    attic.hidden = true;
    attic.autojoin = false;
    attic.private = false;
    world.known = vec![attic, remembered(b"cafe", SecurityFamily::Open)];
    let (result, _, out) = ran(world, &mut Terminal::default(), Command::Known);
    assert_eq!(result, Ok(()));
    assert_eq!(
        out.lines(),
        [
            "SECURITY  AUTOJOIN  ADDRESS   HIDDEN  NETWORK",
            "personal  no        hardware  yes     attic",
            "open      yes       private   no      cafe",
        ]
    );
}

#[test]
fn a_radio_is_shown_and_switched_and_one_of_several_must_be_named() {
    let mut world = World::with_radios(&["wlan0", "wlan1"]);
    world.radios[1].status.radio = false;
    let radio = |iface, on| Command::Radio { iface, on };
    let (result, _, out) = ran(world, &mut Terminal::default(), radio(None, None));
    assert_eq!(result, Ok(()));
    assert_eq!(out.lines(), ["wlan0: on", "wlan1: off"]);

    let world = World::with_radios(&["wlan0", "wlan1"]);
    let (result, _, _) = ran(world, &mut Terminal::default(), radio(None, Some(false)));
    assert_eq!(
        result.unwrap_err().to_string(),
        "this computer has more than one Wi-Fi interface: name one with -i (wlan0, wlan1)"
    );

    let world = World::with_radios(&["wlan0", "wlan1"]);
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        radio(Some(iface("wlan1")), Some(true)),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(world.powers, [(iface("wlan1"), true)]);

    let (result, _, _) = ran(
        World::with_radios(&[]),
        &mut Terminal::default(),
        Command::Status { iface: None },
    );
    assert_eq!(result, Err(Failure::NoRadio));
    let (result, _, _) = ran(
        World::new(),
        &mut Terminal::default(),
        radio(Some(iface("wlan9")), None),
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "wlan9: there is no such Wi-Fi interface or network"
    );
}

#[test]
fn a_service_that_is_not_running_or_refuses_is_said_so() {
    let mut world = World::new();
    world.unreachable = Some(Errno::NotFound);
    let (result, _, _) = ran(world, &mut Terminal::default(), Command::Known);
    assert_eq!(
        result.unwrap_err().to_string(),
        "the wireless service is not running"
    );
    let mut world = World::new();
    world.refuse = Some(Errno::ReadOnly);
    let (result, world, _) = ran(
        world,
        &mut Terminal::default(),
        Command::Disconnect {
            iface: Some(iface("wlan0")),
        },
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "wlan0: only an administrator can change Wi-Fi on this computer"
    );
    assert!(world.disconnects.is_empty());
}

#[test]
fn help_falls_back_to_the_usage_and_the_version_names_the_tool() {
    let (result, _, out) = ran(World::new(), &mut Terminal::default(), Command::Help);
    assert_eq!(result, Ok(()));
    assert_eq!(out.lines().join("\n"), USAGE.trim_end_matches('\n'));
    let (result, _, out) = ran(World::new(), &mut Terminal::default(), Command::Version);
    assert_eq!(result, Ok(()));
    assert!(out.lines()[0].starts_with("wifi (TAIRiX) "));
}

#[test]
fn a_passphrase_file_gives_its_one_line() {
    let line =
        |bytes: &[u8]| passphrase_line(WipedBuf::new(bytes.to_vec())).map(|kept| kept.to_vec());
    assert_eq!(line(b"pass word"), Ok(b"pass word".to_vec()));
    assert_eq!(line(b"pass word\n"), Ok(b"pass word".to_vec()));
    assert_eq!(line(b"pass word\r\n"), Ok(b"pass word".to_vec()));
    assert_eq!(
        line(b" spaced \n"),
        Ok(b" spaced ".to_vec()),
        "spaces are its own"
    );
    assert_eq!(line(b"a\nb"), Err(PassphraseFileError::Lines));
    assert_eq!(line(b"a\n\n"), Err(PassphraseFileError::Lines));
    assert_eq!(line(b""), Err(PassphraseFileError::Empty));
    assert_eq!(line(b"\r\n"), Err(PassphraseFileError::Empty));
}

/// Every locale's `OPTIONS` names exactly the switches the parser accepts,
/// read from the bundle's own `Help/` tree, the one source the image plants.
#[test]
fn help_documents_the_parser_switches() {
    use alloc::format;
    use std::fs;

    const SWITCHES: [(&str, &[&[&str]]); 10] = [
        (
            "`-i IFACE, --interface=IFACE`",
            &[&["-i", "wlan0"], &["--interface=wlan0"]],
        ),
        ("`--hidden`", &[&["connect", "home", "--hidden"]]),
        ("`--open`", &[&["connect", "home", "--open"]]),
        ("`--no-save`", &[&["connect", "home", "--no-save"]]),
        ("`--no-autojoin`", &[&["connect", "home", "--no-autojoin"]]),
        ("`--private`", &[&["connect", "home", "--private"]]),
        (
            "`--hardware-address`",
            &[&["connect", "home", "--hardware-address"]],
        ),
        (
            "`--passphrase-file=FILE`",
            &[&["connect", "home", "--passphrase-file=/p"]],
        ),
        ("`-h, -?, --help`", &[&["-h"], &["-?"], &["--help"]]),
        ("`--version`", &[&["--version"]]),
    ];
    for (_, spellings) in SWITCHES {
        for args in spellings {
            assert!(parse(args).is_ok(), "{args:?}");
        }
    }
    let help_root = format!("{}/Help", env!("CARGO_MANIFEST_DIR"));
    for locale in tairix_help::REQUIRED_LOCALES {
        let path = format!("{help_root}/{locale}/wifi.md");
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        let documented: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("- `-"))
            .filter_map(|line| line.split(" — ").next())
            .map(|key| key.trim_start_matches("- "))
            .collect();
        let pinned: Vec<&str> = SWITCHES.iter().map(|(key, _)| *key).collect();
        assert_eq!(documented, pinned, "{locale}/wifi.md");
    }
}
