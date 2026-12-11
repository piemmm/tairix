//! TAIRiX `configure` — read and set the machine's settings (`plans/APPS.md`).
//!
//! The `sysctl`-shaped settings command: with no operand it lists every
//! setting of the closed registry with its current value; with a key it
//! shows that setting; with a key and a value it changes it. The machine
//! configuration (`system.conf`) is the shared `lib/sysconfig` engine's
//! document — its grammar, key registry, fail-closed parse, and canonical
//! render — and every reader reads it through the same engine, so this tool
//! and those readers can never diverge.
//!
//! Each document has two layers, the image's default and the
//! administrator's, which replaces it whole once it exists
//! (`tairix_abi::driver_store::SystemConfigFile::layers`). A change is made
//! by the settings service, the documents' one writer, to the document as it
//! stands; the kernel admits only a caller holding `CAP_SETTINGS_WRITE`, so
//! only an elevated administrator changes a setting.
//!
//! # Three registries, one command line
//!
//! A key name resolves against the flat `lib/sysconfig` registry first, then
//! the per-interface `<iface>.<suffix>` registry of the network configuration
//! (`network.conf`, `lib/netconfig`), then the `share.<id>.<key>` registry of
//! the shares document (`shares.conf`, `lib/shareconfig`). The flat registry
//! always wins, so no interface alias can ever shadow a machine setting — and
//! the name sets are pinned disjoint by tests over the registries rather than
//! left to the accident that none collides today.
//!
//! Every registry is settable. An invocation names keys from any; every
//! pair is checked against the documents as they stand before the service is
//! asked for anything, and only a document the invocation actually names is
//! changed. The per-interface and share registries have no defaults to fall
//! back to, so they need a spelling for **unset**: the empty value. No key in
//! either accepts an empty value — the engines pin that — which is what
//! makes the spelling unambiguous, and it is what lets one invocation move an
//! interface from a static address to DHCP (`configure wan.ipv4.method dhcp
//! wan.ipv4.address "" wan.ipv4.gateway ""`), a change neither half of which
//! is a consistent document on its own.
//!
//! `--expect <key>=<value>` makes a change against a reading: the change is
//! refused whole, naming what moved, if the document no longer holds that
//! value for the key, so a surface that staged it never overwrites a change
//! it did not see.
//!
//! The network configuration names the machine's hardware and its
//! addresses, so it is read through the service too, and only by an elevated
//! administrator; any other caller's listing shows the machine settings and
//! the shares and says why the network ones are missing.
//!
//! # What this crate is
//!
//! The pure, host-testable core of the tool: the [`parse`]r that maps a
//! command line to a [`Command`], and the [`run`] engine that executes it
//! against injected seams:
//!
//! * [`Documents`] — read a document, or ask the settings service to change
//!   one (the `Run` binary wires the kernel's `system_config_read` and the
//!   service; tests wire the service's own engine over an in-memory volume).
//! * [`NetPolicy`] — hand a saved change to the running network stack.
//! * [`Output`] — write listings and values to the terminal.
//! * `HelpSource` (from `lib/help`) — the tool's own bundle `Help/` tree,
//!   rendered by the `-h`/`-?`/`--help` switches through the one shared
//!   engine (never embedded help text).
//!
//! # Fail closed
//!
//! An unknown option or an extra operand is a usage error that changes
//! nothing; an unknown key or a value outside its key's closed set is
//! refused with the valid choices stated; a document the shared engine
//! cannot fully parse refuses a *set* outright (never a guessed merge) while
//! a *list*/*show* reports the malformation honestly. A refused read or
//! change surfaces the underlying [`Errno`] — a permission denial changes
//! nothing and states its reason. No panic, no partial application.
//!
//! # Layering & safety
//!
//! `no_std` (with `alloc`); the dependencies are the audited `lib/abi` crate,
//! the shared `lib/help` engine, and the three configuration engines, so this
//! userland tool never links a kernel or driver crate. No `unsafe`, and no
//! `unwrap`/`expect`/`panic!` in production paths; nothing writes to fd 3
//! (`stdinfo`).

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::net_ipc::{if_name_str, NetBondConfigMsg, NetInterfaceConfigMsg, NetworkSettings};
use tairix_abi::settings_ipc::Setting;
use tairix_abi::Errno;
use tairix_help::{own_short_help, HelpSource};
use tairix_netconfig::{IfaceKey, InterfaceConfigPlan, NetworkConfig};
use tairix_shareconfig::{ShareKey, SharesConfig};
use tairix_sysconfig::{Key, SystemConfig};
use tairix_util::conf::ValueShape;
use tairix_util::getopt::{Arg, Opt, Order, Refusal, Scan, Takes};

/// The usage banner the short-help switches print when `configure`'s own
/// Help tree is unavailable.
pub const USAGE: &str =
    "usage: configure [<key> [<value> [<key> <value>]...] [--expect <key>=<value>]...] [-h | -?]";

/// Most `<key> <value>` pairs one invocation may set: what one settings
/// change carries, so the pairs any one document is given always fit its one
/// request.
pub const MAX_PAIRS: usize = tairix_abi::settings_ipc::MAX_SETTINGS;

// Every key of the closed registries at once fits one invocation.
const _: () = assert!(
    tairix_sysconfig::Key::ALL.len() + tairix_netconfig::MAX_INTERFACES * IfaceKey::ALL.len()
        <= MAX_PAIRS
);

/// One thing the `configure` tool can do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command<'a> {
    /// List every registry setting and its current value.
    List,
    /// Show one setting's current value.
    Show(&'a str),
    /// Set each named setting to the value beside it, together, each
    /// carrying the value it is expected to hold first where `--expect`
    /// named one.
    ///
    /// Several pairs rather than one, because each document is changed all
    /// or none: applying a group of changes one invocation at a time could
    /// leave it holding half of them if a later one were refused.
    Set(Vec<Setting<'a>>),
    /// Render `configure`'s own short help (`-h`/`-?`/`--help`) through
    /// the same engine as any other command's short help (plans/APPS.md).
    Help,
}

/// Why a command line or an operation was refused.
///
/// Every variant is a fail-closed refusal: nothing was changed, and the
/// rendered message states the reason (and, for a value refusal, the valid
/// choices).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigureError {
    /// An option `getopt` refuses, worded as it words it.
    Option(Refusal),
    /// The operands were not understood: a key left without its value, more
    /// pairs than [`MAX_PAIRS`], or one key named twice.
    Usage,
    /// The named key is outside the closed registry.
    UnknownKey,
    /// The value is outside the named key's closed set.
    InvalidValue(Key),
    /// A per-interface setting was refused: the value is outside the key's
    /// set, the alias is malformed, or the store already declares as many
    /// interfaces as it may.
    InterfaceRefused(IfaceKey, tairix_netconfig::ConfigError),
    /// The edited network document does not hold together (a static method
    /// with no address, a bond with too few members, a document that would
    /// outgrow the store bound). Nothing was written.
    NetworkInconsistent(tairix_netconfig::ConfigError),
    /// A share setting was refused: the value is outside the key's set, the
    /// share id is malformed, or the document already declares as many shares
    /// as it may.
    ShareRefused(ShareKey, tairix_shareconfig::ConfigError),
    /// The edited shares document does not hold together (a share without a
    /// name or a folder, two shares with one name, a document that would
    /// outgrow its bound). Nothing was written.
    SharesInconsistent(tairix_shareconfig::ConfigError),
    /// The machine configuration could not be fully parsed by the shared
    /// engine; a set refuses rather than guess at a merge.
    Malformed(tairix_sysconfig::ParseError),
    /// The network configuration could not be fully parsed by the shared
    /// engine; a listing reports the malformation rather than showing a
    /// document it did not understand.
    NetworkMalformed(tairix_netconfig::ParseError),
    /// The shares document could not be fully parsed by the shared engine.
    SharesMalformed(tairix_shareconfig::ParseError),
    /// A document could not be read.
    Read(SystemConfigFile, Errno),
    /// The settings service did not change a document (e.g. the caller may
    /// not change the machine's settings).
    Write(SystemConfigFile, Errno),
    /// The document no longer held a value the change expected, so nothing
    /// was written: each setting that moved, and the value it now holds.
    Moved(SystemConfigFile, Vec<(String, String)>),
    /// The terminal output could not be delivered.
    Output(Errno),
}

impl fmt::Display for ConfigureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Option(refusal) => write!(f, "{refusal}"),
            Self::Usage => f.write_str("command line not understood"),
            Self::UnknownKey => f.write_str("unknown setting (run `configure` to list them)"),
            Self::InvalidValue(key) => match key.shape() {
                ValueShape::Closed(values) => {
                    write!(f, "invalid value for {}; valid:", key.name())?;
                    for value in values {
                        write!(f, " {value}")?;
                    }
                    Ok(())
                }
                ValueShape::Free(form) => {
                    write!(f, "invalid value for {}; expected {form}", key.name())
                }
            },
            Self::InterfaceRefused(key, err) => match (err, key.shape()) {
                (tairix_netconfig::ConfigError::InvalidValue, ValueShape::Closed(values)) => {
                    write!(f, "invalid value for {}; valid:", key.name())?;
                    for value in values {
                        write!(f, " {value}")?;
                    }
                    Ok(())
                }
                (tairix_netconfig::ConfigError::InvalidValue, ValueShape::Free(form)) => {
                    write!(f, "invalid value for {}; expected {form}", key.name())
                }
                _ => write!(f, "{}: {err}", key.name()),
            },
            Self::ShareRefused(key, err) => match (err, key.shape()) {
                (tairix_shareconfig::ConfigError::InvalidValue, ValueShape::Closed(values)) => {
                    write!(f, "invalid value for share {}; valid:", key.kind())?;
                    for value in values {
                        write!(f, " {value}")?;
                    }
                    Ok(())
                }
                (tairix_shareconfig::ConfigError::InvalidValue, ValueShape::Free(form)) => {
                    write!(f, "invalid value for share {}; expected {form}", key.kind())
                }
                _ => write!(f, "share {}: {err}", key.kind()),
            },
            Self::SharesInconsistent(err) => {
                write!(f, "the shared folders would not hold together: {err}")
            }
            Self::NetworkInconsistent(err) => {
                write!(
                    f,
                    "the network configuration would not hold together: {err}"
                )
            }
            Self::Malformed(err) => write!(f, "the machine settings are not understood: {err}"),
            Self::NetworkMalformed(err) => {
                write!(f, "the network settings are not understood: {err}")
            }
            Self::SharesMalformed(err) => {
                write!(f, "the shared folders are not understood: {err}")
            }
            Self::Read(which, err) => write!(f, "cannot read {}: {err}", document(*which)),
            Self::Write(which, err) => write!(f, "{} were not changed: {err}", document(*which)),
            Self::Moved(which, moved) => {
                write!(
                    f,
                    "{} were not changed: another change landed first",
                    document(*which)
                )?;
                for (at, (name, now)) in moved.iter().enumerate() {
                    let joined = if at == 0 { ':' } else { ',' };
                    write!(f, "{joined} {name} is now {now:?}")?;
                }
                Ok(())
            }
            Self::Output(err) => write!(f, "cannot write output: {err}"),
        }
    }
}

/// How a message names the document `which`.
const fn document(which: SystemConfigFile) -> &'static str {
    match which {
        SystemConfigFile::System => "the machine settings",
        SystemConfigFile::Network => "the network settings",
        SystemConfigFile::Sharing => "the shared folders",
    }
}

/// The machine's settings documents, as `configure` reaches them.
///
/// The `Run` binary has the kernel read the world-readable documents and asks
/// the settings service for the network one and for every change; tests wire
/// the service's own engine over an in-memory volume.
pub trait Documents {
    /// `which` as it stands, empty where neither of its layers exists.
    ///
    /// # Errors
    ///
    /// Any refusal — notably [`Errno::PermissionDenied`] for the network
    /// configuration, which names this machine's hardware and addresses and
    /// only an elevated administrator reads.
    fn read(&self, which: SystemConfigFile) -> Result<String, Errno>;

    /// Ask the settings service to set each of `settings` in `which`, all or
    /// none, answering the document as the change left it.
    ///
    /// # Errors
    ///
    /// The service's refusal — notably [`Errno::PermissionDenied`] when the
    /// caller may not change the machine's settings, and [`Errno::Stale`]
    /// when the document no longer holds a value a setting expected. Nothing
    /// was written.
    fn change(&self, which: SystemConfigFile, settings: &[Setting<'_>]) -> Result<String, Errno>;
}

/// Applies the stack-wide `net.*` policy to the running network stack.
///
/// A saved change takes effect at the next boot; the running stack only
/// learns of it when the policy is delivered over its capability-gated admin
/// endpoint. The `Run` binary backs this with that call; tests wire a
/// recorder. It is a seam rather than a direct call so the tool stays
/// host-testable, and it grants nothing: the kernel gates the endpoint on the
/// caller's `CAP_NET_ADMIN`.
pub trait NetPolicy {
    /// Deliver `settings` to the running network stack.
    ///
    /// # Errors
    ///
    /// Any [`Errno`] the endpoint raises — notably
    /// [`Errno::PermissionDenied`] when the caller does not hold
    /// `CAP_NET_ADMIN`, or [`Errno::NotFound`] when no network stack is
    /// running. The change has already been saved either way.
    fn apply(&self, settings: NetworkSettings) -> Result<(), Errno>;

    /// The machine's usable physical RAM in bytes, or zero when the
    /// figure is not available.
    ///
    /// A `net.*` *capacity* is derived from the machine rather than
    /// written down, so rendering this document into a policy needs the
    /// machine as well as the document. It sits on this seam because the
    /// engine performs no I/O of its own, and because the boot-time
    /// deliverer reads the same ungated total — the two must agree about
    /// the same document or a live edit and the next boot would differ.
    fn machine_ram_bytes(&self) -> u64;

    /// Ask the running stack to adopt one managed interface's configuration
    /// — the same framed message the device manager delivers at boot, so a
    /// live edit and a boot-time read cannot mean different things.
    ///
    /// # Errors
    ///
    /// Any [`Errno`] the endpoint raises, notably [`Errno::NotFound`] when
    /// the interface has not bound to a device yet.
    fn apply_interface(&self, config: &NetInterfaceConfigMsg) -> Result<(), Errno>;

    /// Compose (or recompose) a bond interface in the running stack.
    ///
    /// # Errors
    ///
    /// As [`apply_interface`](Self::apply_interface); [`Errno::NotFound`]
    /// additionally means a declared member has not bound yet.
    fn apply_bond(&self, config: &NetBondConfigMsg) -> Result<(), Errno>;
}

pub use tairix_util::output::Output;

/// What each of `configure`'s options means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flag {
    Help,
    Expect,
}

/// `configure`'s options: the reserved help switches, and the expectation a
/// change is made against.
const OPTIONS: &[Opt<Flag>] = &[
    Opt::flag('h', &["help"], Flag::Help),
    Opt::letter('?', Takes::Nothing, Flag::Help),
    Opt::long(&["expect"], Takes::Value, Flag::Expect),
];

/// Parse `args` (the tool's arguments, excluding the program name) into a
/// [`Command`].
///
/// The grammar is `configure [<key> [<value> [<key> <value>]...]
/// [--expect <key>=<value>]...] [-h | -?]`, read as GNU's `getopt_long` reads
/// it ([`Scan`]): options anywhere among the operands, `--` ending them, so a
/// value that begins with a dash can still be given.
///
/// * `-h` / `-?` / `--help` — the reserved short-help switches
///   (plans/APPS.md; they win immediately).
/// * no operand — list every setting.
/// * one operand — show that setting.
/// * pairs of operands — set each setting to the value beside it.
/// * `--expect <key>=<value>` — set `<key>` only while the document holds
///   `<value>` for it.
///
/// # Errors
///
/// * [`ConfigureError::Option`] — an option `getopt` refuses, in its words.
/// * [`ConfigureError::Usage`] — a key left without its value, more pairs
///   than [`MAX_PAIRS`], or an expectation that is not `<key>=<value>`, names
///   a key the command line does not set, or names one twice.
pub fn parse<'a>(args: &'a [&'a str]) -> Result<Command<'a>, ConfigureError> {
    let mut operands: Vec<&'a str> = Vec::new();
    let mut expected: Vec<(&'a str, &'a str)> = Vec::new();
    for arg in Scan::new(OPTIONS, args, Order::Permute) {
        match arg.map_err(ConfigureError::Option)? {
            Arg::Operand(operand) => operands.push(operand),
            Arg::Opt(Flag::Help, _) => return Ok(Command::Help),
            Arg::Opt(Flag::Expect, value) => {
                let pair = value.and_then(|value| value.split_once('='));
                expected.push(pair.ok_or(ConfigureError::Usage)?);
            }
        }
    }
    match operands.len() {
        0 | 1 if !expected.is_empty() => Err(ConfigureError::Usage),
        0 => Ok(Command::List),
        1 => Ok(Command::Show(operands[0])),
        // An odd count past the first leaves a key with no value, which is
        // a command line that says nothing rather than one to guess at.
        len if len % 2 == 1 => Err(ConfigureError::Usage),
        len if len / 2 > MAX_PAIRS => Err(ConfigureError::Usage),
        _ => {
            let mut settings: Vec<Setting<'a>> = operands
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| Setting::new(pair[0], pair[1]))
                .collect();
            for (name, held) in expected {
                let setting = settings
                    .iter_mut()
                    .find(|setting| setting.name == name && setting.expected.is_none())
                    .ok_or(ConfigureError::Usage)?;
                *setting = setting.expecting(held);
            }
            Ok(Command::Set(settings))
        }
    }
}

/// Execute `command` against the injected seams.
///
/// # Errors
///
/// The [`ConfigureError`] naming the refusal; nothing was changed and
/// nothing partial was written.
pub fn run(
    command: Command<'_>,
    locale: Option<&str>,
    documents: &dyn Documents,
    policy: &dyn NetPolicy,
    help: &dyn HelpSource,
    output: &dyn Output,
    diagnostics: &dyn Output,
) -> Result<(), ConfigureError> {
    match command {
        Command::Help => {
            // The tool's own Help document through the one shared engine;
            // the usage banner stands in when no document can be served (a
            // build without the bundle's documents) so `-h` never fails.
            let bytes = own_short_help(help, locale, "configure")
                .unwrap_or_else(|| format!("{USAGE}\n").into_bytes());
            output.write_all(&bytes).map_err(ConfigureError::Output)
        }
        Command::List => list(documents, output, diagnostics),
        Command::Show(name) => {
            let mut text = held_value(resolve(name)?, documents)?;
            text.push('\n');
            output
                .write_all(text.as_bytes())
                .map_err(ConfigureError::Output)
        }
        Command::Set(pairs) => set(&pairs, documents, policy, diagnostics),
    }
}

/// What a listing says in place of the network settings when the caller may
/// not read them.
const NETWORK_NOT_SHOWN: &str =
    "the network settings are not shown: only an elevated administrator reads them\n";

/// List every flat-registry setting, then every per-interface one the network
/// configuration holds, then every share setting.
///
/// A caller that may not read the network configuration still gets the
/// machine's settings and the shares, and is told why the rest are missing.
fn list(
    documents: &dyn Documents,
    output: &dyn Output,
    diagnostics: &dyn Output,
) -> Result<(), ConfigureError> {
    let config = load(documents)?;
    let mut text = String::new();
    for key in Key::ALL {
        text.push_str(key.name());
        text.push(' ');
        text.push_str(&config.render_value(*key));
        text.push('\n');
    }
    // Only the per-interface keys the document actually holds: that registry
    // has no defaults to print, and a wall of unset keys would say nothing.
    let refused = match load_network(documents) {
        Ok(network) => {
            for iface in network.interfaces() {
                for key in IfaceKey::ALL {
                    if let Some(value) = iface.render_value(*key) {
                        text.push_str(&iface.name);
                        text.push('.');
                        text.push_str(key.name());
                        text.push(' ');
                        text.push_str(&value);
                        text.push('\n');
                    }
                }
            }
            false
        }
        Err(ConfigureError::Read(SystemConfigFile::Network, Errno::PermissionDenied)) => true,
        Err(err) => return Err(err),
    };
    for share in load_shares(documents)?.shares() {
        for (key, value) in share.settings() {
            let mut spelled = [0u8; tairix_shareconfig::MAX_KEY_LEN];
            text.push_str(key.setting_name(share.id(), &mut spelled));
            text.push(' ');
            text.push_str(&value);
            text.push('\n');
        }
    }
    output
        .write_all(text.as_bytes())
        .map_err(ConfigureError::Output)?;
    if refused {
        diagnostics
            .write_all(NETWORK_NOT_SHOWN.as_bytes())
            .map_err(ConfigureError::Output)?;
    }
    Ok(())
}

/// Change each named setting, then hand what was saved to the running stack.
fn set(
    pairs: &[Setting<'_>],
    documents: &dyn Documents,
    policy: &dyn NetPolicy,
    diagnostics: &dyn Output,
) -> Result<(), ConfigureError> {
    // Every pair is resolved and checked against the documents as they stand
    // before the service is asked for anything, so a command line naming an
    // unknown key or an invalid value changes nothing at all, and the refusal
    // says exactly which.
    let named = resolve_all(pairs)?;
    let pairs_of = |which: SystemConfigFile| -> Vec<Setting<'_>> {
        pairs
            .iter()
            .zip(&named)
            .filter(|(_, (key, _))| key.document() == which)
            .map(|(pair, _)| *pair)
            .collect()
    };
    let machine_pairs = pairs_of(SystemConfigFile::System);
    let network_pairs = pairs_of(SystemConfigFile::Network);
    let share_pairs = pairs_of(SystemConfigFile::Sharing);
    if !machine_pairs.is_empty() {
        check_machine(&named, documents)?;
    }
    let current = if network_pairs.is_empty() {
        None
    } else {
        Some(check_network(&named, documents)?)
    };
    if !share_pairs.is_empty() {
        check_shares(&named, documents)?;
    }

    // The documents are changed by one request each with no transaction
    // between them, so a command naming several changes them in order and
    // reports the first refusal — every one having been checked, a refusal
    // here is the service's answer and not a half-understood intent.
    let mut saved = Vec::new();
    let mut change = |which: SystemConfigFile, settings: &[Setting<'_>]| {
        if settings.is_empty() {
            return Ok(None);
        }
        match documents.change(which, settings) {
            Ok(written) => {
                saved.push(which);
                Ok(Some(written))
            }
            Err(err) => {
                // Saying only that this document failed would leave the
                // reader believing nothing was written.
                if !saved.is_empty() {
                    let _ = diagnostics.write_all(saved_only(&saved, which).as_bytes());
                }
                Err(refused(err, which, settings, documents))
            }
        }
    };
    let machine = change(SystemConfigFile::System, &machine_pairs)?;
    let network = change(SystemConfigFile::Network, &network_pairs)?
        .zip(current)
        .map(|(written, current)| (current, written));
    change(SystemConfigFile::Sharing, &share_pairs)?;

    // Saving a change is half of it: the running stack learns of it over its
    // own admin surface, from the document the service wrote. Applying is a
    // separate, refusable action — a refusal (no stack running, or no
    // `CAP_NET_ADMIN`) leaves the saved setting standing for the next boot
    // and is reported rather than fatal.
    let mut notice = String::new();
    if let Some(written) = machine.as_deref() {
        let keys = machine_network_keys(&named);
        if !keys.is_empty() {
            let delivered = SystemConfig::parse(written)
                .map_err(|_| Errno::OutOfRange)
                .and_then(|config| {
                    policy.apply(config.network_settings(policy.machine_ram_bytes()))
                });
            if let Err(err) = delivered {
                notice.push_str(&deferred_notice(&keys, err));
            }
        }
    }
    if let Some((current, written)) = network {
        match NetworkConfig::parse(&written) {
            Ok(after) => notice.push_str(&apply_interfaces(&current, &after, policy)),
            Err(_) => notice.push_str(NETWORK_NOT_TOLD),
        }
    }
    notice.push_str(&audio_notice(&named));
    if notice.is_empty() {
        return Ok(());
    }
    // A diagnostic, so it never lands in the stdout a script parses.
    diagnostics
        .write_all(notice.as_bytes())
        .map_err(ConfigureError::Output)
}

/// Resolve every `<key> <value>` pair against the two registries, refusing a
/// key named twice.
///
/// One pass before anything is loaded, so a command line that says two
/// things about one setting — there is no order in which both are honoured —
/// changes nothing.
fn resolve_all<'a>(pairs: &[Setting<'a>]) -> Result<Vec<(Named<'a>, &'a str)>, ConfigureError> {
    let mut named: Vec<(Named<'a>, &'a str)> = Vec::with_capacity(pairs.len());
    for &Setting { name, value, .. } in pairs {
        let key = resolve(name)?;
        if named.iter().any(|(seen, _)| *seen == key) {
            return Err(ConfigureError::Usage);
        }
        named.push((key, value));
    }
    Ok(named)
}

/// Check every flat-registry pair against the machine configuration as it
/// stands.
fn check_machine(
    named: &[(Named<'_>, &str)],
    documents: &dyn Documents,
) -> Result<(), ConfigureError> {
    let mut config = load(documents)?;
    for (key, value) in named {
        let Named::System(key) = key else {
            continue;
        };
        config
            .set(*key, value)
            .map_err(|_| ConfigureError::InvalidValue(*key))?;
    }
    Ok(())
}

/// Check every share pair against the shares document as it stands, the
/// edits accumulating on one draft checked whole, as a share's name and folder
/// are added together.
fn check_shares(
    named: &[(Named<'_>, &str)],
    documents: &dyn Documents,
) -> Result<(), ConfigureError> {
    let mut draft = load_shares(documents)?.edit();
    for (key, value) in named {
        let Named::Share(id, key) = key else {
            continue;
        };
        draft
            .apply(id, *key, value)
            .map_err(|err| ConfigureError::ShareRefused(*key, err))?;
    }
    draft.commit().map_err(ConfigureError::SharesInconsistent)?;
    Ok(())
}

/// Check every per-interface pair against the network configuration as it
/// stands, answering that configuration.
///
/// The edits accumulate on one draft and are checked whole at the commit,
/// because a consistency rule spanning keys — moving an interface from a
/// static address to DHCP — has no ordering in which each half alone is a
/// document the parser would accept.
fn check_network(
    named: &[(Named<'_>, &str)],
    documents: &dyn Documents,
) -> Result<NetworkConfig, ConfigureError> {
    let current = load_network(documents)?;
    let mut draft = current.edit();
    for (key, value) in named {
        let Named::Interface(iface, key) = key else {
            continue;
        };
        draft
            .apply(iface, *key, value)
            .map_err(|err| ConfigureError::InterfaceRefused(*key, err))?;
    }
    draft
        .commit()
        .map_err(ConfigureError::NetworkInconsistent)?;
    Ok(current)
}

/// The `net.*` keys this invocation set, which is what a refused live apply
/// names in its notice.
fn machine_network_keys(named: &[(Named<'_>, &str)]) -> Vec<Key> {
    named
        .iter()
        .filter_map(|(key, _)| match key {
            Named::System(key) if key.is_network() => Some(*key),
            Named::System(_) | Named::Interface(..) | Named::Share(..) => None,
        })
        .collect()
}

/// Ask the running stack to adopt the interfaces the edit actually changed,
/// answering with the notice a refusal earns (empty when everything landed).
///
/// Only what changed: the plan an interface implies is compared either side
/// of the edit, so an interface the command line did not touch is not
/// reconfigured, and one it did — including a member whose bond took it over
/// — is.
fn apply_interfaces(
    current: &NetworkConfig,
    edited: &NetworkConfig,
    policy: &dyn NetPolicy,
) -> String {
    let before = InterfaceConfigPlan::of(current);
    let after = InterfaceConfigPlan::of(edited);
    let mut notice = String::new();
    for msg in &after.messages {
        if before.message_for(&msg.alias).as_ref() == Some(msg) {
            continue;
        }
        if let Err(err) = policy.apply_interface(msg) {
            notice.push_str(&interface_notice(&msg.alias, err));
        }
    }
    for bond in &after.bonds {
        if before.bond_for(&bond.alias).as_ref() == Some(bond) {
            continue;
        }
        if let Err(err) = policy.apply_bond(bond) {
            notice.push_str(&interface_notice(&bond.alias, err));
        }
    }
    // An interface the edit removed keeps running with the configuration the
    // stack was last given: the admin surface carries no "forget this
    // interface" message, so saying so is the only honest answer.
    for msg in &before.messages {
        if after.message_for(&msg.alias).is_none() {
            notice.push_str(&removed_notice(&msg.alias));
        }
    }
    for reject in &after.rejected {
        // Only one this edit broke: an interface that was already
        // unbindable is not this invocation's news, and calling it "saved"
        // would claim the run had touched it.
        if !before.rejected.contains(reject) {
            notice.push_str(&rejected_notice(reject));
        }
    }
    notice
}

/// The notice a saved-but-not-applied interface change reports.
fn interface_notice(alias: &[u8; tairix_abi::net_ipc::IF_NAME_LEN], err: Errno) -> String {
    format!(
        "{}: saved; the running network stack did not accept it ({err}); it applies at next \
         boot\n",
        if_name_str(alias)
    )
}

/// The notice an interface dropped from the document earns: the store no
/// longer declares it, but the stack has no message that would retire it.
fn removed_notice(alias: &[u8; tairix_abi::net_ipc::IF_NAME_LEN]) -> String {
    format!(
        "{}: removed from the configuration; the running network stack keeps it until next \
         boot\n",
        if_name_str(alias)
    )
}

/// The notice an interface the plan refuses earns: it is saved, but nothing
/// can bind it to hardware, so it will never come up.
fn rejected_notice(alias: &[u8; tairix_abi::net_ipc::IF_NAME_LEN]) -> String {
    format!(
        "{}: saved; it has neither match.mac nor match.node, so no device can be bound to it\n",
        if_name_str(alias)
    )
}

/// What a run reports when the documents in `saved` were written and `refused`
/// was then refused: they are separate documents with nothing spanning them,
/// so which part stands has to be said rather than inferred.
fn saved_only(saved: &[SystemConfigFile], refused: SystemConfigFile) -> String {
    let mut text = String::new();
    for (at, which) in saved.iter().enumerate() {
        if at > 0 {
            text.push_str(" and ");
        }
        text.push_str(document(*which));
    }
    format!("{text} were saved; {} were not\n", document(refused))
}

/// What a run reports when the service's answer to a network change cannot be
/// read back, so the running stack cannot be told what was saved.
const NETWORK_NOT_TOLD: &str =
    "the network settings were saved; the running network stack was not told, and takes them at next boot\n";

/// The notice a saved-but-not-applied `net.*` change reports: the settings
/// are persisted, the running stack did not take them, and why.
fn deferred_notice(keys: &[Key], err: Errno) -> String {
    let mut named = String::new();
    for key in keys.iter().filter(|key| key.is_network()) {
        if !named.is_empty() {
            named.push_str(", ");
        }
        named.push_str(key.name());
    }
    format!(
        "{named}: saved; the running network stack did not accept it ({err}); it applies at next \
         boot\n"
    )
}

/// The notice a saved `audio.*` change reports: the audio service holds no
/// filesystem capability, so the device manager hands it the baseline when
/// it next reads the store, and `audioctl` is what changes the running
/// machine. Empty when no audio key was named.
fn audio_notice(named: &[(Named<'_>, &str)]) -> String {
    let mut keys = String::new();
    for (key, _) in named {
        if let Named::System(key) = key {
            if key.is_audio() {
                if !keys.is_empty() {
                    keys.push_str(", ");
                }
                keys.push_str(key.name());
            }
        }
    }
    if keys.is_empty() {
        return keys;
    }
    format!("{keys}: saved; it applies at next boot, and `audioctl` changes the running machine\n")
}

/// Which registry a key name on the command line belongs to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Named<'a> {
    /// A key of the flat machine-configuration registry.
    System(Key),
    /// An interface alias and a key of the per-interface registry.
    Interface(&'a str, IfaceKey),
    /// A share id and a key of the share registry.
    Share(&'a str, ShareKey),
}

impl Named<'_> {
    /// The document the key belongs to.
    const fn document(self) -> SystemConfigFile {
        match self {
            Self::System(_) => SystemConfigFile::System,
            Self::Interface(..) => SystemConfigFile::Network,
            Self::Share(..) => SystemConfigFile::Sharing,
        }
    }
}

/// Resolve a key name against the registries, flat one first.
///
/// The order is what makes a machine setting unshadowable: an interface
/// alias is operator-chosen text, so a store that named one `net` must
/// still never take `net.ipv4.enabled` away from the machine registry. The
/// interface and share registries name nothing in common, which a test pins,
/// so an interface aliased `share` keeps every key of its own.
///
/// # Errors
///
/// [`ConfigureError::UnknownKey`] when the name is in no registry.
fn resolve(name: &str) -> Result<Named<'_>, ConfigureError> {
    if let Some(key) = Key::from_name(name) {
        return Ok(Named::System(key));
    }
    // The key grammars are the engines', not second copies of them here.
    if let Ok((iface, key)) = tairix_netconfig::resolve_name(name) {
        return Ok(Named::Interface(iface, key));
    }
    let (id, key) =
        tairix_shareconfig::resolve_name(name).map_err(|_| ConfigureError::UnknownKey)?;
    Ok(Named::Share(id, key))
}

/// What the document holding `named` holds for it, as its registry spells it.
/// An unset per-interface key has none to show: the document holds only what
/// was written, so the answer is the empty one rather than a default this
/// registry does not have.
fn held_value(named: Named<'_>, documents: &dyn Documents) -> Result<String, ConfigureError> {
    Ok(match named {
        Named::System(key) => load(documents)?.render_value(key),
        Named::Interface(iface, key) => load_network(documents)?
            .interface(iface)
            .and_then(|found| found.render_value(key))
            .unwrap_or_default(),
        Named::Share(id, key) => load_shares(documents)?.value(id, key).unwrap_or_default(),
    })
}

/// The refusal the service answered a change of `which` with: where another
/// change landed first, each of `settings` whose expectation the document no
/// longer meets, with what it holds now — none named where that cannot be
/// read.
fn refused(
    err: Errno,
    which: SystemConfigFile,
    settings: &[Setting<'_>],
    documents: &dyn Documents,
) -> ConfigureError {
    match (err, which) {
        (Errno::Stale, _) => ConfigureError::Moved(
            which,
            settings
                .iter()
                .filter_map(|setting| {
                    let held = setting.expected?;
                    let now = held_value(resolve(setting.name).ok()?, documents).ok()?;
                    (now != held).then(|| (String::from(setting.name), now))
                })
                .collect(),
        ),
        (err, which) => ConfigureError::Write(which, err),
    }
}

/// The network configuration as it stands.
///
/// A document the shared engine cannot fully parse is a
/// [`ConfigureError::NetworkMalformed`] refusal, for the same reason the
/// machine configuration's is: this tool never guesses at a partial intent.
fn load_network(documents: &dyn Documents) -> Result<NetworkConfig, ConfigureError> {
    let text = documents
        .read(SystemConfigFile::Network)
        .map_err(|err| ConfigureError::Read(SystemConfigFile::Network, err))?;
    NetworkConfig::parse(&text).map_err(ConfigureError::NetworkMalformed)
}

/// The shares document as it stands, refused whole where the shared engine
/// cannot fully parse it.
fn load_shares(documents: &dyn Documents) -> Result<SharesConfig, ConfigureError> {
    let text = documents
        .read(SystemConfigFile::Sharing)
        .map_err(|err| ConfigureError::Read(SystemConfigFile::Sharing, err))?;
    SharesConfig::parse(&text).map_err(ConfigureError::SharesMalformed)
}

/// The machine configuration as it stands.
///
/// A document the shared engine cannot fully parse is a
/// [`ConfigureError::Malformed`] refusal: the tool never guesses at a
/// partial intent, and a later set never merges into a document it did not
/// understand.
fn load(documents: &dyn Documents) -> Result<SystemConfig, ConfigureError> {
    let text = documents
        .read(SystemConfigFile::System)
        .map_err(|err| ConfigureError::Read(SystemConfigFile::System, err))?;
    SystemConfig::parse(&text).map_err(ConfigureError::Malformed)
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
