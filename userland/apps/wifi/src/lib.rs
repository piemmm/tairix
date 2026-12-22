//! `wifi`: the machine's Wi-Fi from a terminal.
//!
//! It shows each radio's connection, scans for networks and lists those in
//! range, joins one and waits to say how the join ended, leaves it, and
//! lists, forgets and changes the networks the machine remembers. Every
//! request goes to the wireless service (`wland`), which decides who may make
//! it: an administrator, or the person at the machine. The tool holds no
//! authority of its own over the radios and states a refusal with its reason.
//!
//! A passphrase never appears on the command line: it is asked on the
//! terminal with echo off, or read from a file only its owner may read, into
//! a buffer erased once the join is sent. A network is named in
//! [`ssid_shown`]'s form, which every listing prints, so any name a radio
//! hears can be read off a listing and typed back.

#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::{if_name_field, if_name_str};
use tairix_abi::secret::Secret;
use tairix_abi::stdinfo::{Human, JsonStr, Severity, StdInfoKind, StdInfoRecord, Suggestion};
use tairix_abi::wlan::{
    Band, BandSet, IfName, JoinFailure, JoinFlags, JoinOutcome, JoinRequest, NetworkKey,
    SecurityClass, SecurityFamily, Ssid, WlanInterfaceRecord, WlanKnownRecord, WlanNetworkRecord,
    WlanStatus, JOIN_SETTLE_NS, PASSPHRASE_MAX, SCAN_SETTLE_NS,
};
use tairix_abi::{Errno, MacAddr};
use tairix_help::{own_short_help, HelpSource};
use tairix_util::getopt::{Arg, Opt, Order, Refusal, Scan, Takes};
use tairix_util::output::Output;
use tairix_util::quote::{quote, quote_if_needed};
use tairix_util::secret::{SecretFileRefusal, SecretRefusal, WipedBuf};
use tairix_wlanclient::{
    failure_text, listing_order, progress_of, rate_text, ssid_mixes_scripts, ssid_parse,
    ssid_shown, Client, JoinProgress, Transport, WlanError,
};

/// The command word the tool's help and `stdinfo` records go by.
pub const OWN_WORD: &str = "wifi";

/// What the short-help switches print when the bundle's own Help tree cannot
/// be read.
pub const USAGE: &str = "\
Usage: wifi [status] [-i IFACE]
       wifi scan|list [-i IFACE]
       wifi connect NETWORK [-i IFACE] [--hidden] [--open] [--no-save]
                    [--no-autojoin] [--private|--hardware-address]
                    [--passphrase-file=FILE]
       wifi disconnect [-i IFACE]
       wifi known
       wifi forget NETWORK [--open]
       wifi autojoin|private NETWORK on|off [--open]
       wifi radio [on|off] [-i IFACE]
Show and change this computer's Wi-Fi. A passphrase is asked with echo off,
or read from a file only you may read.
";

/// The longest passphrase file read: the passphrase and the line ending a
/// text file closes it with.
pub const PASSPHRASE_FILE_MAX: usize = PASSPHRASE_MAX + "\r\n".len();

/// A network named on the command line: its name, and whether the open
/// network of that name is meant rather than the secured one.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Named {
    /// Its name.
    pub ssid: Ssid,
    /// The open network of that name.
    pub open: bool,
}

/// How a join is to be made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Connect {
    /// The radio, when named.
    pub iface: Option<IfName>,
    /// The network.
    pub network: Named,
    /// It hides its name, so it is probed for by name.
    pub hidden: bool,
    /// Remember it.
    pub save: bool,
    /// Join it again on its own when in range.
    pub autojoin: bool,
    /// Join from the network's private address (`true`) or the radio's own
    /// (`false`); the machine's default when `None`.
    pub private: Option<bool>,
    /// Read the passphrase from this file.
    pub passphrase_file: Option<String>,
}

/// What `wifi` was asked to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    /// Each radio's connection, or the named one's.
    Status {
        /// The radio, when named.
        iface: Option<IfName>,
    },
    /// Scan, then list what the scan found.
    Scan {
        /// The radio, when named.
        iface: Option<IfName>,
    },
    /// The networks the radio last saw.
    List {
        /// The radio, when named.
        iface: Option<IfName>,
    },
    /// Join a network.
    Connect(Connect),
    /// Leave the network joined.
    Disconnect {
        /// The radio, when named.
        iface: Option<IfName>,
    },
    /// The remembered networks.
    Known,
    /// Forget a remembered network.
    Forget(Named),
    /// Turn joining a remembered network on its own on or off.
    Autojoin(Named, bool),
    /// Turn joining a remembered network from its private address on or off.
    Private(Named, bool),
    /// Each radio's power, or turn the radio on or off.
    Radio {
        /// The radio, when named.
        iface: Option<IfName>,
        /// The power asked for; `None` shows it.
        on: Option<bool>,
    },
    /// Show the tool's own short help.
    Help,
    /// Show the version.
    Version,
}

/// Why an argument vector is not a command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageError {
    /// A command word the tool does not have.
    UnknownCommand(String),
    /// An option `getopt` refuses, or one the command does not take, worded
    /// as `getopt` words it.
    Option(Refusal),
    /// The command needs this operand.
    Missing(&'static str),
    /// An operand past those the command takes.
    Extra(String),
    /// Not an interface name.
    Interface(String),
    /// Not a network name in the form a listing prints.
    Network(String),
    /// Neither `on` nor `off`.
    Switch(String),
    /// `--private` and `--hardware-address` together.
    Addresses,
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(word) => write!(f, "unknown command {}", quote(word)),
            Self::Option(refusal) => write!(f, "{refusal}"),
            Self::Missing(what) => write!(f, "missing {what}"),
            Self::Extra(operand) => write!(f, "extra operand {}", quote(operand)),
            Self::Interface(text) => write!(
                f,
                "{}: an interface is named in lowercase letters, digits, - and _, as wifi status names it",
                quote(text)
            ),
            Self::Network(text) => write!(
                f,
                "{}: a network name is 1 to 32 octets, a backslash beginning \\\\ or \\xHH",
                quote(text)
            ),
            Self::Switch(text) => write!(f, "{}: say on or off", quote(text)),
            Self::Addresses => {
                f.write_str("--private and --hardware-address cannot both be given")
            }
        }
    }
}

/// What each of `wifi`'s options means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flag {
    Help,
    Version,
    Interface,
    Hidden,
    Open,
    NoSave,
    NoAutojoin,
    Private,
    Hardware,
    PassphraseFile,
}

const HELP: Opt<Flag> = Opt::flag('h', &["help"], Flag::Help);
const QUERY: Opt<Flag> = Opt::letter('?', Takes::Nothing, Flag::Help);
const VERSION: Opt<Flag> = Opt::long(&["version"], Takes::Nothing, Flag::Version);
const INTERFACE: Opt<Flag> = Opt::valued('i', &["interface"], Flag::Interface);
const OPEN: Opt<Flag> = Opt::long(&["open"], Takes::Nothing, Flag::Open);

/// Every option, which the first reading finds the operands among.
const EVERY_OPTION: &[Opt<Flag>] = &[
    HELP,
    QUERY,
    VERSION,
    INTERFACE,
    OPEN,
    Opt::long(&["hidden"], Takes::Nothing, Flag::Hidden),
    Opt::long(&["no-save"], Takes::Nothing, Flag::NoSave),
    Opt::long(&["no-autojoin"], Takes::Nothing, Flag::NoAutojoin),
    Opt::long(&["private"], Takes::Nothing, Flag::Private),
    Opt::long(&["hardware-address"], Takes::Nothing, Flag::Hardware),
    Opt::long(&["passphrase-file"], Takes::Value, Flag::PassphraseFile),
];

/// The options of a command that acts on a radio.
const RADIO_OPTIONS: &[Opt<Flag>] = &[HELP, QUERY, VERSION, INTERFACE];

/// The options of a command that names a remembered network.
const NAMED_OPTIONS: &[Opt<Flag>] = &[HELP, QUERY, VERSION, OPEN];

/// The options of a command that takes none of its own.
const BARE_OPTIONS: &[Opt<Flag>] = &[HELP, QUERY, VERSION];

/// The options read for `word`'s command, or `None` for no such command.
fn options_of(word: &str) -> Option<&'static [Opt<Flag>]> {
    Some(match word {
        "status" | "scan" | "list" | "disconnect" | "radio" => RADIO_OPTIONS,
        "connect" => EVERY_OPTION,
        "forget" | "autojoin" | "private" => NAMED_OPTIONS,
        "known" => BARE_OPTIONS,
        _ => return None,
    })
}

/// The options a command line gave, read against its command's own table.
#[derive(Default)]
struct Given<'a> {
    iface: Option<&'a str>,
    passphrase_file: Option<&'a str>,
    switches: Vec<Flag>,
}

impl Given<'_> {
    fn has(&self, flag: Flag) -> bool {
        self.switches.contains(&flag)
    }
}

/// Read the argument vector, the program's own name excluded.
///
/// It is read as GNU's `getopt_long` reads it ([`Scan`]): options anywhere
/// among the operands, clustered, a long one by any unambiguous prefix, `--`
/// ending them. The help switches and `--version` answer at once. The first
/// operand is the command word, `status` when there is none, and an option
/// is refused, as `getopt` words it, by a command that does not take it.
///
/// # Errors
///
/// The [`UsageError`] the first malformed argument makes.
pub fn parse(args: &[&str]) -> Result<Command, UsageError> {
    let mut words: Vec<&str> = Vec::new();
    for arg in Scan::new(EVERY_OPTION, args, Order::Permute) {
        match arg.map_err(UsageError::Option)? {
            Arg::Operand(word) => words.push(word),
            Arg::Opt(Flag::Help, _) => return Ok(Command::Help),
            Arg::Opt(Flag::Version, _) => return Ok(Command::Version),
            Arg::Opt(..) => {}
        }
    }
    let (word, operands) = words
        .split_first()
        .map_or(("status", &[][..]), |(word, operands)| (*word, operands));
    let table = options_of(word).ok_or_else(|| UsageError::UnknownCommand(String::from(word)))?;
    let mut given = Given::default();
    for arg in Scan::new(table, args, Order::Permute) {
        match arg.map_err(UsageError::Option)? {
            Arg::Opt(Flag::Interface, value) => given.iface = value,
            Arg::Opt(Flag::PassphraseFile, value) => given.passphrase_file = value,
            Arg::Opt(Flag::Help | Flag::Version, _) | Arg::Operand(_) => {}
            Arg::Opt(switch, _) => given.switches.push(switch),
        }
    }
    let iface = given.iface.map(interface).transpose()?;
    let open = given.has(Flag::Open);
    let (command, taken) = match word {
        "status" => (Command::Status { iface }, 0),
        "scan" => (Command::Scan { iface }, 0),
        "list" => (Command::List { iface }, 0),
        "disconnect" => (Command::Disconnect { iface }, 0),
        "known" => (Command::Known, 0),
        "radio" => {
            let on = operands.first().map(|text| switch(text)).transpose()?;
            (Command::Radio { iface, on }, usize::from(on.is_some()))
        }
        "connect" => {
            let (private, hardware) = (given.has(Flag::Private), given.has(Flag::Hardware));
            if private && hardware {
                return Err(UsageError::Addresses);
            }
            let connect = Connect {
                iface,
                network: named(operands, open)?,
                hidden: given.has(Flag::Hidden),
                save: !given.has(Flag::NoSave),
                autojoin: !given.has(Flag::NoAutojoin),
                private: (private || hardware).then_some(private),
                passphrase_file: given.passphrase_file.map(String::from),
            };
            (Command::Connect(connect), 1)
        }
        "forget" => (Command::Forget(named(operands, open)?), 1),
        "autojoin" | "private" => {
            let network = named(operands, open)?;
            let text = operands.get(1).ok_or(UsageError::Missing("on or off"))?;
            let on = switch(text)?;
            let command = if word == "autojoin" {
                Command::Autojoin(network, on)
            } else {
                Command::Private(network, on)
            };
            (command, 2)
        }
        _ => return Err(UsageError::UnknownCommand(String::from(word))),
    };
    match operands.get(taken) {
        Some(extra) => Err(UsageError::Extra(String::from(*extra))),
        None => Ok(command),
    }
}

fn interface(text: &str) -> Result<IfName, UsageError> {
    if_name_field(text).map_err(|_| UsageError::Interface(String::from(text)))
}

fn named(operands: &[&str], open: bool) -> Result<Named, UsageError> {
    let text = operands.first().ok_or(UsageError::Missing("a network"))?;
    let refused = || UsageError::Network(String::from(*text));
    let ssid = ssid_parse(text).map_err(|_| refused())?;
    if ssid.is_empty() {
        return Err(refused());
    }
    Ok(Named { ssid, open })
}

fn switch(text: &str) -> Result<bool, UsageError> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(UsageError::Switch(String::from(text))),
    }
}

/// The wireless notice, armed before the program reads anything, and the
/// clock a command that waits on the service reads.
pub trait Notices {
    /// The monotonic clock, in nanoseconds.
    fn now(&self) -> u64;

    /// Park until the wireless notice moves or the clock reaches
    /// `deadline_ns`.
    ///
    /// # Errors
    ///
    /// The wait itself failing.
    fn wait(&mut self, deadline_ns: u64) -> Result<(), Errno>;
}

/// Where a passphrase comes from.
pub trait Secrets {
    /// Print `prompt` and read a passphrase with echo off.
    ///
    /// # Errors
    ///
    /// Why none was read.
    fn ask(&mut self, prompt: &str) -> Result<WipedBuf, SecretRefusal>;

    /// The file `path`, at most [`PASSPHRASE_FILE_MAX`] bytes, read only
    /// where it may hold a secret for the caller the kernel attests.
    ///
    /// # Errors
    ///
    /// Why it could not be read, or may not be.
    fn file(&mut self, path: &str) -> Result<WipedBuf, SecretFileRefusal>;
}

/// Why a passphrase file gave no passphrase.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PassphraseFileError {
    /// It could not be read, or may not hold a secret.
    Read(SecretFileRefusal),
    /// It is not UTF-8 text.
    NotText,
    /// It holds more than the passphrase's one line.
    Lines,
    /// It is empty.
    Empty,
}

impl fmt::Display for PassphraseFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(why) => write!(f, "{why}"),
            Self::NotText => f.write_str("it is not UTF-8 text"),
            Self::Lines => f.write_str("it holds more than the passphrase's one line"),
            Self::Empty => f.write_str("it is empty"),
        }
    }
}

/// Why a command did not complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Failure {
    /// The wireless service's answer, about the radio or network named.
    Service {
        /// What it was about, as shown; empty for the service as a whole.
        about: String,
        /// The answer.
        error: WlanError,
    },
    /// The computer has no radio.
    NoRadio,
    /// It has more than one, and none was named.
    WhichRadio(Vec<IfName>),
    /// No network of that name is in range, nor remembered.
    NotInRange(Named),
    /// No network of that name is remembered.
    NotRemembered(Named),
    /// The network's security is one this computer does not join.
    Unjoinable(Ssid, SecurityClass),
    /// A passphrase was given for an open network.
    OpenTakesNoPassphrase(Ssid),
    /// No passphrase was read.
    NoPassphrase(SecretRefusal),
    /// The passphrase file gave none.
    PassphraseFile(String, PassphraseFileError),
    /// The join failed.
    JoinFailed {
        /// The network.
        ssid: Ssid,
        /// Why.
        failure: JoinFailure,
        /// The 802.11 status or reason code; 0 for none.
        code: u16,
    },
    /// The join was still under way when its bound ran out.
    JoinUnsettled(Ssid),
    /// The scan was still under way when its bound ran out.
    ScanUnsettled(IfName),
    /// The wireless notice could not be waited on.
    Wait(Errno),
    /// Standard output failed.
    Output(Errno),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Service { about, error } if about.is_empty() => write!(f, "{error}"),
            Self::Service { about, error } => write!(f, "{}: {error}", quote_if_needed(about)),
            Self::NoRadio => f.write_str("this computer has no Wi-Fi interface"),
            Self::WhichRadio(radios) => {
                f.write_str("this computer has more than one Wi-Fi interface: name one with -i (")?;
                for (at, iface) in radios.iter().enumerate() {
                    let gap = if at == 0 { "" } else { ", " };
                    write!(f, "{gap}{}", if_name_str(iface))?;
                }
                f.write_str(")")
            }
            Self::NotInRange(named) => write!(
                f,
                "{}: no {}network of that name is in range; one that hides its name is joined \
                 with --hidden",
                shown(&named.ssid),
                if named.open { "open " } else { "" }
            ),
            Self::NotRemembered(named) => write!(
                f,
                "{}: no {}network of that name is remembered",
                shown(&named.ssid),
                if named.open { "open " } else { "" }
            ),
            Self::Unjoinable(ssid, SecurityClass::Enterprise) => write!(
                f,
                "{}: its security is 802.1X (enterprise), which this computer does not join",
                shown(ssid)
            ),
            Self::Unjoinable(ssid, _) => write!(
                f,
                "{}: its security is WEP or WPA, which this computer refuses as unsafe",
                shown(ssid)
            ),
            Self::OpenTakesNoPassphrase(ssid) => {
                write!(f, "{}: an open network takes no passphrase", shown(ssid))
            }
            Self::NoPassphrase(why) => write!(f, "no passphrase was read: {why}"),
            Self::PassphraseFile(path, why) => {
                write!(f, "passphrase file {}: {why}", quote_if_needed(path))
            }
            Self::JoinFailed {
                ssid,
                failure,
                code: 0,
            } => write!(f, "{}: {}", shown(ssid), failure_text(*failure)),
            Self::JoinFailed {
                ssid,
                failure,
                code,
            } => write!(
                f,
                "{}: {} (code {code})",
                shown(ssid),
                failure_text(*failure)
            ),
            Self::JoinUnsettled(ssid) => write!(
                f,
                "{}: the join is still under way; wifi status shows how it ends",
                shown(ssid)
            ),
            Self::ScanUnsettled(iface) => {
                write!(f, "{}: the scan did not finish in time", if_name_str(iface))
            }
            Self::Wait(errno) => write!(f, "the wireless notice could not be waited on: {errno}"),
            Self::Output(errno) => write!(f, "standard output failed: {errno}"),
        }
    }
}

/// A network's name as a message holds it.
fn shown(ssid: &Ssid) -> String {
    format!("{}", quote_if_needed(&ssid_shown(ssid)))
}

/// What the tool reaches the world through.
pub struct Seams<'a, T: Transport> {
    /// The wireless service.
    pub client: &'a mut Client<T>,
    /// The wireless notice and the clock.
    pub notices: &'a mut dyn Notices,
    /// Where a passphrase comes from.
    pub secrets: &'a mut dyn Secrets,
    /// The tool's own `Help/` tree.
    pub help: &'a dyn HelpSource,
    /// Standard output, and the advisory stream.
    pub out: &'a dyn Output,
}

/// Carry out `command`; `locale` chooses the short help's language.
///
/// # Errors
///
/// The [`Failure`] that stopped the command.
pub fn run<T: Transport>(
    command: Command,
    locale: Option<&str>,
    seams: &mut Seams<'_, T>,
) -> Result<(), Failure> {
    let mut shell = Shell {
        seams,
        escaped: false,
    };
    let done = shell.carry_out(command, locale);
    if shell.escaped {
        shell.escaped_schema();
    }
    done
}

/// A command under way: the seams, and whether anything it printed escaped
/// part of a network's name.
struct Shell<'s, 'a, T: Transport> {
    seams: &'s mut Seams<'a, T>,
    escaped: bool,
}

impl<T: Transport> Shell<'_, '_, T> {
    fn carry_out(&mut self, command: Command, locale: Option<&str>) -> Result<(), Failure> {
        match command {
            Command::Help => {
                let text = own_short_help(self.seams.help, locale, OWN_WORD)
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .unwrap_or_else(|| String::from(USAGE));
                self.emit(text.trim_end_matches('\n'))
            }
            Command::Version => self.emit(&format!(
                "{OWN_WORD} (TAIRiX) {}",
                env!("CARGO_PKG_VERSION")
            )),
            Command::Status { iface } => {
                let statuses = if let Some(iface) = iface {
                    alloc::vec![self.status(iface)?]
                } else {
                    let radios = self.interfaces()?;
                    if radios.is_empty() {
                        return Err(Failure::NoRadio);
                    }
                    radios.iter().map(|radio| radio.status).collect()
                };
                for status in &statuses {
                    self.status_block(status)?;
                }
                Ok(())
            }
            Command::Scan { iface } => {
                let iface = self.radio(iface)?;
                self.scan_now(iface)?;
                self.listing(iface)
            }
            Command::List { iface } => {
                let iface = self.radio(iface)?;
                self.listing(iface)
            }
            Command::Connect(connect) => self.connect(&connect),
            Command::Disconnect { iface } => {
                let iface = self.radio(iface)?;
                let disconnected = self.seams.client.disconnect(iface);
                self.on_radio(iface, disconnected)
            }
            Command::Known => self.known_listing(),
            Command::Forget(named) => {
                let network = self.remembered(&named)?;
                let forgotten = self.seams.client.forget(network);
                about_network(&network, forgotten)
            }
            Command::Autojoin(named, on) => {
                let network = self.remembered(&named)?;
                let changed = self.seams.client.set_autojoin(network, on);
                about_network(&network, changed)
            }
            Command::Private(named, on) => {
                let network = self.remembered(&named)?;
                let changed = self.seams.client.set_private(network, on);
                about_network(&network, changed)
            }
            Command::Radio { iface, on: None } => {
                let radios = self.interfaces()?;
                let shown: Vec<&WlanInterfaceRecord> = radios
                    .iter()
                    .filter(|radio| iface.is_none_or(|named| radio.iface() == named))
                    .collect();
                match (iface, shown.is_empty()) {
                    (Some(named), true) => {
                        return Err(self.radio_failure(named, WlanError::Refused(Errno::NotFound)));
                    }
                    (None, true) => return Err(Failure::NoRadio),
                    _ => {}
                }
                for radio in shown {
                    let power = if radio.status.radio { "on" } else { "off" };
                    self.emit(&format!("{}: {power}", if_name_str(&radio.iface())))?;
                }
                Ok(())
            }
            Command::Radio {
                iface,
                on: Some(on),
            } => {
                let iface = self.radio(iface)?;
                let set = self.seams.client.set_radio(iface, on);
                self.on_radio(iface, set)
            }
        }
    }

    fn emit(&self, line: &str) -> Result<(), Failure> {
        let out = self.seams.out;
        out.write_all(line.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .map_err(Failure::Output)
    }

    /// `ssid` as a listing prints it, noting when part of it was escaped.
    fn shown_name(&mut self, ssid: &Ssid) -> String {
        let shown = ssid_shown(ssid);
        self.escaped |= shown.as_bytes() != ssid.as_bytes();
        shown
    }

    fn on_radio(&mut self, iface: IfName, result: Result<(), WlanError>) -> Result<(), Failure> {
        result.map_err(|error| self.radio_failure(iface, error))
    }

    /// A refusal about `iface`; one the radio's power explains is followed
    /// by the suggestion to turn it on.
    fn radio_failure(&self, iface: IfName, error: WlanError) -> Failure {
        if error == WlanError::Refused(Errno::DeviceOffline) {
            self.radio_off_record(iface);
        }
        Failure::Service {
            about: String::from(if_name_str(&iface)),
            error,
        }
    }

    fn whole_service(error: WlanError) -> Failure {
        Failure::Service {
            about: String::new(),
            error,
        }
    }

    fn interfaces(&mut self) -> Result<Vec<WlanInterfaceRecord>, Failure> {
        self.seams.client.interfaces().map_err(Self::whole_service)
    }

    /// The radios a command shows: the one named, or every one.
    fn radios(&mut self, iface: Option<IfName>) -> Result<Vec<IfName>, Failure> {
        if let Some(iface) = iface {
            return Ok(alloc::vec![iface]);
        }
        let radios: Vec<IfName> = self
            .interfaces()?
            .iter()
            .map(WlanInterfaceRecord::iface)
            .collect();
        if radios.is_empty() {
            return Err(Failure::NoRadio);
        }
        Ok(radios)
    }

    /// The one radio a command acts on: the one named, or the only one.
    fn radio(&mut self, iface: Option<IfName>) -> Result<IfName, Failure> {
        let radios = self.radios(iface)?;
        match radios.as_slice() {
            [only] => Ok(*only),
            _ => Err(Failure::WhichRadio(radios)),
        }
    }

    fn status(&mut self, iface: IfName) -> Result<WlanStatus, Failure> {
        self.seams
            .client
            .status(iface)
            .map_err(|error| self.radio_failure(iface, error))
    }

    /// Read the radio's status as the notice moves until `settled` says how
    /// it ended, answering `None` once `deadline_ns` has passed with it
    /// still unsettled.
    fn watch<R>(
        &mut self,
        iface: IfName,
        deadline_ns: u64,
        mut settled: impl FnMut(&WlanStatus) -> Option<R>,
    ) -> Result<Option<R>, Failure> {
        loop {
            let status = self.status(iface)?;
            if let Some(outcome) = settled(&status) {
                return Ok(Some(outcome));
            }
            if self.seams.notices.now() >= deadline_ns {
                return Ok(None);
            }
            self.seams
                .notices
                .wait(deadline_ns)
                .map_err(Failure::Wait)?;
        }
    }

    /// Scan, and wait for a scan to finish after it was asked for.
    fn scan_now(&mut self, iface: IfName) -> Result<(), Failure> {
        let before = self.status(iface)?.scans;
        let asked = self.seams.client.scan(iface);
        self.on_radio(iface, asked)?;
        let deadline = self.seams.notices.now().saturating_add(SCAN_SETTLE_NS);
        let finished = self.watch(iface, deadline, |status| {
            if status.scans != before {
                Some(Ok(()))
            } else if !status.radio {
                Some(Err(WlanError::Refused(Errno::DeviceOffline)))
            } else {
                None
            }
        })?;
        match finished {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(self.radio_failure(iface, error)),
            None => Err(Failure::ScanUnsettled(iface)),
        }
    }

    fn networks(&mut self, iface: IfName) -> Result<Vec<WlanNetworkRecord>, Failure> {
        self.seams
            .client
            .networks(iface)
            .map_err(|error| self.radio_failure(iface, error))
    }

    fn listing(&mut self, iface: IfName) -> Result<(), Failure> {
        let networks = self.networks(iface)?;
        let networks = listing_order(&networks);
        self.emit(&network_row(
            "", "SIGNAL", "QUALITY", "SECURITY", "BANDS", "NETWORK",
        ))?;
        for network in &networks {
            let standing = if network.connected {
                '*'
            } else if network.known {
                '+'
            } else {
                ' '
            };
            let caution = if ssid_mixes_scripts(&network.ssid) {
                "!"
            } else {
                ""
            };
            let name = self.shown_name(&network.ssid);
            self.emit(&network_row(
                &format!("{standing}{caution}"),
                &format!("{}", network.signal_dbm),
                &format!("{}%", network.quality),
                network.security.as_str(),
                &bands(network.bands),
                &name,
            ))?;
        }
        if networks.is_empty() && !self.status(iface)?.radio {
            self.radio_off_record(iface);
        }
        Ok(())
    }

    fn known_listing(&mut self) -> Result<(), Failure> {
        let known = self.seams.client.known().map_err(Self::whole_service)?;
        self.emit(&known_row(
            "SECURITY", "AUTOJOIN", "ADDRESS", "HIDDEN", "NETWORK",
        ))?;
        for record in &known {
            let name = self.shown_name(&record.network.ssid);
            self.emit(&known_row(
                record.network.family.as_str(),
                yes_no(record.autojoin),
                if record.private {
                    "private"
                } else {
                    "hardware"
                },
                yes_no(record.hidden),
                &name,
            ))?;
        }
        Ok(())
    }

    fn status_block(&mut self, status: &WlanStatus) -> Result<(), Failure> {
        self.emit(&format!(
            "{}: {}",
            if_name_str(&status.iface),
            status.state.as_str()
        ))?;
        if let Some(link) = &status.link {
            let name = self.shown_name(&link.network.ssid);
            let rows = [
                ("network:", name),
                ("security:", String::from(link.security.as_str())),
                (
                    "signal:",
                    format!("{} dBm ({}%)", link.signal_dbm, link.quality),
                ),
                (
                    "channel:",
                    format!(
                        "{} ({}, {} MHz)",
                        link.channel.number(),
                        link.channel.band().as_str(),
                        link.width.mhz()
                    ),
                ),
                ("access point:", mac(link.bssid)),
                (
                    "address:",
                    format!(
                        "{} ({})",
                        mac(link.address),
                        if link.private { "private" } else { "hardware" }
                    ),
                ),
            ];
            for (key, value) in rows {
                self.emit(&detail(key, &value))?;
            }
            if link.tx_rate_kbps != 0 {
                self.emit(&detail("rate:", &rate_text(link.tx_rate_kbps)))?;
            }
        }
        if status.outcome == JoinOutcome::Failed {
            let mut said = String::from(failure_text(status.failure));
            if status.failure_code != 0 {
                let _ = write!(said, " (code {})", status.failure_code);
            }
            self.emit(&detail("last join:", &said))?;
        }
        Ok(())
    }

    /// The remembered network `named` names: the secured one of its name
    /// unless the open one is asked for, else the open one.
    fn remembered(&mut self, named: &Named) -> Result<NetworkKey, Failure> {
        let known = self.seams.client.known().map_err(Self::whole_service)?;
        pick_remembered(&known, named).ok_or(Failure::NotRemembered(*named))
    }

    fn connect(&mut self, connect: &Connect) -> Result<(), Failure> {
        let iface = self.radio(connect.iface)?;
        let named = connect.network;
        let (network, remembered) = self.target(iface, connect)?;
        let passphrase = self.passphrase(connect, &network, remembered)?;
        let text =
            core::str::from_utf8(&passphrase).map_err(|_| match &connect.passphrase_file {
                Some(path) => Failure::PassphraseFile(path.clone(), PassphraseFileError::NotText),
                None => Failure::NoPassphrase(SecretRefusal::NotText),
            })?;
        let mut flags = JoinFlags::empty();
        for (wanted, flag) in [
            (connect.hidden, JoinFlags::HIDDEN),
            (connect.save, JoinFlags::SAVE),
            (connect.autojoin, JoinFlags::AUTOJOIN),
            (connect.private == Some(true), JoinFlags::PRIVATE),
            (connect.private == Some(false), JoinFlags::HARDWARE),
        ] {
            if wanted {
                flags = flags.with(flag);
            }
        }
        let joined = self.seams.client.join(&JoinRequest {
            iface,
            network,
            flags,
            passphrase: Secret::new(text),
        });
        drop(passphrase);
        let attempt = joined.map_err(|error| Failure::Service {
            about: ssid_shown(&named.ssid),
            error,
        })?;
        let deadline = self.seams.notices.now().saturating_add(JOIN_SETTLE_NS);
        let outcome = self.watch(iface, deadline, |status| {
            match progress_of(status, attempt) {
                JoinProgress::Joining => None,
                settled => Some(settled),
            }
        })?;
        match outcome {
            Some(JoinProgress::Connected(link)) => {
                let name = self.shown_name(&link.network.ssid);
                self.emit(&format!("{}: connected to {name}", if_name_str(&iface)))
            }
            Some(JoinProgress::Failed { failure, code }) => {
                if failure == JoinFailure::WrongPassphrase && remembered {
                    self.forget_record(&named);
                }
                Err(Failure::JoinFailed {
                    ssid: named.ssid,
                    failure,
                    code,
                })
            }
            Some(JoinProgress::Superseded) => Err(Failure::JoinFailed {
                ssid: named.ssid,
                failure: JoinFailure::Superseded,
                code: 0,
            }),
            Some(JoinProgress::Joining) | None => Err(Failure::JoinUnsettled(named.ssid)),
        }
    }

    /// The network a join is for, and whether it is remembered: one hiding
    /// its name by what the command line says of it; else the one of its
    /// name in range, the remembered one, or the one a fresh scan finds.
    fn target(&mut self, iface: IfName, connect: &Connect) -> Result<(NetworkKey, bool), Failure> {
        let named = connect.network;
        let known = self.seams.client.known().map_err(Self::whole_service)?;
        if connect.hidden {
            let family = if named.open {
                SecurityFamily::Open
            } else {
                SecurityFamily::Personal
            };
            let network = NetworkKey {
                ssid: named.ssid,
                family,
            };
            let remembered = known.iter().any(|record| record.network == network);
            return Ok((network, remembered));
        }
        let mut networks = self.networks(iface)?;
        if pick_in_range(&networks, &named).is_none() {
            if let Some(network) = pick_remembered(&known, &named) {
                return Ok((network, true));
            }
            self.scan_now(iface)?;
            networks = self.networks(iface)?;
        }
        let record = pick_in_range(&networks, &named).ok_or(Failure::NotInRange(named))?;
        let family = record
            .security
            .family()
            .ok_or(Failure::Unjoinable(named.ssid, record.security))?;
        if family == SecurityFamily::Personal
            && networks.iter().any(|other| {
                other.ssid == named.ssid && other.security.family() == Some(SecurityFamily::Open)
            })
        {
            self.also_open_record(&named.ssid);
        }
        let network = NetworkKey {
            ssid: named.ssid,
            family,
        };
        let remembered = known.iter().any(|record| record.network == network);
        Ok((network, remembered))
    }

    /// The passphrase a join carries: none for an open network, nor for a
    /// remembered one that keeps its own; else the file's, or one asked for.
    fn passphrase(
        &mut self,
        connect: &Connect,
        network: &NetworkKey,
        remembered: bool,
    ) -> Result<WipedBuf, Failure> {
        let file = connect.passphrase_file.as_deref();
        if network.family == SecurityFamily::Open {
            return match file {
                Some(_) => Err(Failure::OpenTakesNoPassphrase(network.ssid)),
                None => Ok(WipedBuf::new(Vec::new())),
            };
        }
        match file {
            Some(path) => {
                let read = self.seams.secrets.file(path).map_err(|why| {
                    Failure::PassphraseFile(String::from(path), PassphraseFileError::Read(why))
                })?;
                passphrase_line(read)
                    .map_err(|why| Failure::PassphraseFile(String::from(path), why))
            }
            None if remembered => Ok(WipedBuf::new(Vec::new())),
            None => {
                let prompt = format!("Passphrase for {}: ", ssid_shown(&network.ssid));
                self.seams
                    .secrets
                    .ask(&prompt)
                    .map_err(Failure::NoPassphrase)
            }
        }
    }

    fn info(&self, record: &StdInfoRecord<'_>) {
        let mut buf = alloc::vec![0u8; record.jsonl_len()];
        if let Ok(len) = record.write_jsonl(&mut buf) {
            self.seams.out.info(&buf[..len]);
        }
    }

    fn radio_off_record(&self, iface: IfName) {
        let argv = [OWN_WORD, "radio", "on", "-i", if_name_str(&iface)];
        let ai = format!(
            "{{\"subject\":\"wifi_radio\",\"radio\":{},\"on\":false,\"suggestion\":{}}}",
            JsonStr(if_name_str(&iface)),
            Suggestion::new(&argv)
        );
        self.info(
            &StdInfoRecord::new(
                OWN_WORD,
                StdInfoKind::Suggestion,
                "wifi.radio_off",
                Severity::Info,
                Human::with_suggestion(
                    "The Wi-Fi radio is off.",
                    "Use `wifi radio on` to turn it on.",
                ),
            )
            .with_ai(&ai),
        );
    }

    fn also_open_record(&self, ssid: &Ssid) {
        let name = ssid_shown(ssid);
        let argv = [OWN_WORD, "connect", "--open", name.as_str()];
        let ai = format!(
            "{{\"subject\":\"wifi_network\",\"network\":{},\"chosen\":\"personal\",\
             \"also_in_range\":\"open\",\"suggestion\":{}}}",
            JsonStr(&name),
            Suggestion::new(&argv)
        );
        self.info(
            &StdInfoRecord::new(
                OWN_WORD,
                StdInfoKind::Context,
                "wifi.open_namesake",
                Severity::Info,
                Human::with_suggestion(
                    "An open network of the same name is in range too.",
                    "Use `wifi connect --open` to join that one instead.",
                ),
            )
            .with_ai(&ai),
        );
    }

    fn forget_record(&self, named: &Named) {
        let name = ssid_shown(&named.ssid);
        let mut argv = alloc::vec![OWN_WORD, "forget"];
        if named.open {
            argv.push("--open");
        }
        argv.push(name.as_str());
        let ai = format!(
            "{{\"subject\":\"wifi_network\",\"network\":{},\"remembered\":true,\
             \"failure\":\"wrong_passphrase\",\"suggestion\":{}}}",
            JsonStr(&name),
            Suggestion::new(&argv)
        );
        self.info(
            &StdInfoRecord::new(
                OWN_WORD,
                StdInfoKind::Suggestion,
                "wifi.remembered_passphrase_refused",
                Severity::Info,
                Human::with_suggestion(
                    "The remembered passphrase was refused.",
                    "Use `wifi forget` and connect again to give the new one.",
                ),
            )
            .with_ai(&ai),
        );
    }

    fn escaped_schema(&self) {
        self.info(
            &StdInfoRecord::new(
                OWN_WORD,
                StdInfoKind::Schema,
                "wifi.ssid_escaped",
                Severity::Info,
                Human::message("Some network names hold octets shown as \\xHH."),
            )
            .with_ai(
                "{\"subject\":\"wifi_network_names\",\"encoding\":\"escaped\",\
                 \"escapes\":[\"\\\\\\\\\",\"\\\\xHH\"],\"operands_take_the_same_form\":true}",
            ),
        );
    }
}

/// `result`, a refusal about the remembered `network` stated with its name.
fn about_network(network: &NetworkKey, result: Result<(), WlanError>) -> Result<(), Failure> {
    result.map_err(|error| Failure::Service {
        about: ssid_shown(&network.ssid),
        error,
    })
}

/// The network in range `named` names: the secured one of its name unless
/// the open one is asked for, else the open one, else one this computer
/// cannot join, which refuses the join with its reason.
fn pick_in_range<'n>(
    networks: &'n [WlanNetworkRecord],
    named: &Named,
) -> Option<&'n WlanNetworkRecord> {
    let of = |family: Option<SecurityFamily>| {
        networks
            .iter()
            .find(|record| record.ssid == named.ssid && record.security.family() == family)
    };
    if named.open {
        return of(Some(SecurityFamily::Open));
    }
    of(Some(SecurityFamily::Personal))
        .or_else(|| of(Some(SecurityFamily::Open)))
        .or_else(|| of(None))
}

/// The remembered network `named` names, by the same rule.
fn pick_remembered(known: &[WlanKnownRecord], named: &Named) -> Option<NetworkKey> {
    let of = |family: SecurityFamily| {
        let network = NetworkKey {
            ssid: named.ssid,
            family,
        };
        known
            .iter()
            .any(|record| record.network == network)
            .then_some(network)
    };
    if named.open {
        return of(SecurityFamily::Open);
    }
    of(SecurityFamily::Personal).or_else(|| of(SecurityFamily::Open))
}

/// The passphrase a passphrase file holds: its one line, the line ending a
/// text file closes it with dropped.
///
/// # Errors
///
/// [`PassphraseFileError::Lines`] for a second line, and
/// [`PassphraseFileError::Empty`] for no passphrase.
fn passphrase_line(mut file: WipedBuf) -> Result<WipedBuf, PassphraseFileError> {
    let mut len = file.len();
    if file[..len].ends_with(b"\n") {
        len -= 1;
        if file[..len].ends_with(b"\r") {
            len -= 1;
        }
    }
    if file[..len].contains(&b'\n') {
        return Err(PassphraseFileError::Lines);
    }
    if len == 0 {
        return Err(PassphraseFileError::Empty);
    }
    file.truncate(len);
    Ok(file)
}

fn network_row(
    marker: &str,
    signal: &str,
    quality: &str,
    security: &str,
    bands: &str,
    name: &str,
) -> String {
    format!("{marker:<2}  {signal:<6}  {quality:<7}  {security:<15}  {bands:<16}  {name}")
}

fn known_row(security: &str, autojoin: &str, address: &str, hidden: &str, name: &str) -> String {
    format!("{security:<8}  {autojoin:<8}  {address:<8}  {hidden:<6}  {name}")
}

fn detail(key: &str, value: &str) -> String {
    format!("  {key:<13} {value}")
}

const fn yes_no(on: bool) -> &'static str {
    if on {
        "yes"
    } else {
        "no"
    }
}

fn bands(set: BandSet) -> String {
    let mut out = String::new();
    for band in Band::ALL.into_iter().filter(|band| set.contains(*band)) {
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(band.as_str());
    }
    out
}

fn mac(address: MacAddress) -> String {
    format!("{}", MacAddr(*address.as_octets()))
}

#[cfg(test)]
mod tests;
