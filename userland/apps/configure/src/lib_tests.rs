extern crate std;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::net_ipc::{if_name_str, NetBondConfigMsg, NetInterfaceConfigMsg, NetworkSettings};
use tairix_abi::origin::{CapabilitySummary, Origin, ProcId, TrustDomain};
use tairix_abi::settings_ipc::{
    decode_reply, encode_set, Setting, SETTINGS_REPLY_MAX, SETTINGS_REQUEST_MAX,
};
use tairix_abi::{CapabilityId, Errno};
use tairix_help::HelpSource;
use tairix_netconfig::IfaceKey;
use tairix_settingsd::{DocumentStore, SettingsService};
use tairix_sysconfig::{Key, SystemConfig};

use super::{parse, run, Command, ConfigureError, Documents, NetPolicy, Output, USAGE};

const fn slot(which: SystemConfigFile) -> usize {
    which.as_u8() as usize
}

/// Both layers of every document.
#[derive(Default)]
struct Layers {
    administrator: [Option<String>; SystemConfigFile::ALL.len()],
    image: [Option<String>; SystemConfigFile::ALL.len()],
}

impl Layers {
    fn effective(&self, which: SystemConfigFile) -> Option<String> {
        self.administrator[slot(which)]
            .clone()
            .or_else(|| self.image[slot(which)].clone())
    }
}

/// The layers as the settings service reaches them.
struct Volume<'a>(&'a RefCell<Layers>);

impl DocumentStore for Volume<'_> {
    fn read(&mut self, which: SystemConfigFile) -> Result<Option<String>, Errno> {
        Ok(self.0.borrow().effective(which))
    }

    fn replace(&mut self, which: SystemConfigFile, text: &str) -> Result<(), Errno> {
        self.0.borrow_mut().administrator[slot(which)] = Some(text.to_string());
        Ok(())
    }
}

/// The machine: its documents, and the real settings service changing
/// them for an elevated administrator. `None` models the fresh
/// installation.
#[derive(Default)]
struct Machine {
    layers: RefCell<Layers>,
    read_refusal: [Option<Errno>; SystemConfigFile::ALL.len()],
    change_refusal: [Option<Errno>; SystemConfigFile::ALL.len()],
}

impl Machine {
    fn holding(machine: Option<&str>, network: Option<&str>) -> Self {
        let fresh = Self::default();
        {
            let mut layers = fresh.layers.borrow_mut();
            layers.administrator[slot(SystemConfigFile::System)] = machine.map(String::from);
            layers.administrator[slot(SystemConfigFile::Network)] = network.map(String::from);
        }
        fresh
    }

    fn network(text: &str) -> Self {
        Self::holding(None, Some(text))
    }

    /// The administrator's layer of `which`.
    fn stored(&self, which: SystemConfigFile) -> Option<String> {
        self.layers.borrow().administrator[slot(which)].clone()
    }

    fn stored_network(&self) -> String {
        self.stored(SystemConfigFile::Network).unwrap_or_default()
    }
}

fn administrator() -> Origin {
    let mut capabilities = CapabilitySummary::EMPTY;
    capabilities.insert(CapabilityId::SETTINGS_WRITE);
    Origin::new(
        TrustDomain::User,
        1000,
        1000,
        7,
        ProcId::from_raw([7; 16]),
        capabilities,
        0,
    )
}

impl Documents for Machine {
    fn read(&self, which: SystemConfigFile) -> Result<String, Errno> {
        match self.read_refusal[slot(which)] {
            Some(err) => Err(err),
            None => Ok(self.layers.borrow().effective(which).unwrap_or_default()),
        }
    }

    fn change(&self, which: SystemConfigFile, settings: &[Setting<'_>]) -> Result<String, Errno> {
        if let Some(err) = self.change_refusal[slot(which)] {
            return Err(err);
        }
        let mut request = vec![0u8; SETTINGS_REQUEST_MAX];
        let len = encode_set(which, settings, &mut request)?;
        let mut reply = vec![0u8; SETTINGS_REPLY_MAX];
        let len = SettingsService::new(Volume(&self.layers), tairix_log::DiscardSink).serve(
            &administrator(),
            &request[..len],
            &mut reply,
        );
        decode_reply(&reply[..len]).map(String::from)
    }
}

/// A capturing output fixture.
#[derive(Default)]
struct MemOutput {
    bytes: RefCell<Vec<u8>>,
}

impl Output for MemOutput {
    fn write_all(&self, bytes: &[u8]) -> Result<(), Errno> {
        self.bytes.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }
}

impl MemOutput {
    fn text(&self) -> String {
        String::from_utf8(self.bytes.borrow().clone()).expect("utf-8 output")
    }
}

/// A recording [`NetPolicy`]: captures each delivered policy and
/// answers with a scripted result.
struct MemPolicy {
    applied: RefCell<Vec<NetworkSettings>>,
    interfaces: RefCell<Vec<NetInterfaceConfigMsg>>,
    bonds: RefCell<Vec<NetBondConfigMsg>>,
    result: Result<(), Errno>,
}

impl MemPolicy {
    fn accepting() -> Self {
        Self {
            applied: RefCell::new(Vec::new()),
            interfaces: RefCell::new(Vec::new()),
            bonds: RefCell::new(Vec::new()),
            result: Ok(()),
        }
    }

    fn refusing(err: Errno) -> Self {
        Self {
            result: Err(err),
            ..Self::accepting()
        }
    }

    /// The aliases of every interface the run pushed, in order.
    fn pushed(&self) -> Vec<String> {
        self.interfaces
            .borrow()
            .iter()
            .map(|msg| String::from(if_name_str(&msg.alias)))
            .collect()
    }
}

impl NetPolicy for MemPolicy {
    fn apply(&self, settings: NetworkSettings) -> Result<(), Errno> {
        self.applied.borrow_mut().push(settings);
        self.result
    }

    fn machine_ram_bytes(&self) -> u64 {
        // A 1 GiB machine, so a derived capacity in an asserted
        // policy is a fixed figure rather than the host's own RAM.
        1024 * 1024 * 1024
    }

    fn apply_interface(&self, config: &NetInterfaceConfigMsg) -> Result<(), Errno> {
        self.interfaces.borrow_mut().push(*config);
        self.result
    }

    fn apply_bond(&self, config: &NetBondConfigMsg) -> Result<(), Errno> {
        self.bonds.borrow_mut().push(*config);
        self.result
    }
}

/// A help source with no documents, so the usage banner stands in.
struct NoHelp;

impl HelpSource for NoHelp {
    fn locale_dirs(&self) -> Result<Vec<String>, tairix_help::SourceError> {
        Ok(Vec::new())
    }
    fn read(
        &self,
        _locale_dir: &str,
        _file_name: &str,
    ) -> Result<Option<Vec<u8>>, tairix_help::SourceError> {
        Ok(None)
    }
}

/// Run `command` on `machine`, giving back the outcome, stdout and the
/// diagnostic stream.
fn run_on(
    command: Command<'_>,
    machine: &Machine,
    policy: &MemPolicy,
) -> (Result<(), ConfigureError>, String, String) {
    let output = MemOutput::default();
    let diagnostics = MemOutput::default();
    let outcome = run(
        command,
        None,
        machine,
        policy,
        &NoHelp,
        &output,
        &diagnostics,
    );
    (outcome, output.text(), diagnostics.text())
}

/// `(name, value)` pairs as settings expecting nothing.
fn settings_of<'a>(pairs: &[(&'a str, &'a str)]) -> Vec<Setting<'a>> {
    pairs
        .iter()
        .map(|&(name, value)| Setting::new(name, value))
        .collect()
}

/// Run a set of `<key> <value>` pairs on `machine`, giving back the
/// run's outcome and the diagnostic stream it wrote.
fn set_pairs(
    pairs: &[(&str, &str)],
    machine: &Machine,
    policy: &MemPolicy,
) -> (Result<(), ConfigureError>, String) {
    let (outcome, _, diagnostics) = run_on(Command::Set(settings_of(pairs)), machine, policy);
    (outcome, diagnostics)
}

#[test]
fn parse_maps_the_grammar() {
    assert_eq!(parse(&[]), Ok(Command::List));
    assert_eq!(parse(&["os.loginType"]), Ok(Command::Show("os.loginType")));
    assert_eq!(
        parse(&["os.loginType", "graphical"]),
        Ok(Command::Set(settings_of(&[("os.loginType", "graphical")]))),
    );
    assert_eq!(parse(&["-h"]), Ok(Command::Help));
    assert_eq!(parse(&["-?"]), Ok(Command::Help));
    assert_eq!(parse(&["--help"]), Ok(Command::Help));
    // Help wins wherever it appears.
    assert_eq!(parse(&["os.loginType", "-h"]), Ok(Command::Help));
}

#[test]
fn parse_refuses_extra_operands() {
    assert_eq!(parse(&["a", "b", "c"]), Err(ConfigureError::Usage));
}

/// GNU 9.4's words for each refusal.
fn refused(args: &[&str]) -> String {
    parse(args).expect_err("refused").to_string()
}

#[test]
fn a_refused_option_is_worded_as_getopt_words_it() {
    assert_eq!(refused(&["-x"]), "invalid option -- 'x'");
    assert_eq!(refused(&["--frob"]), "unrecognized option '--frob'");
    assert_eq!(
        refused(&["--help=x"]),
        "option '--help' doesn't allow an argument"
    );
}

/// GNU 9.4 reads `configure os.loginType --he` as
/// `configure os.loginType --help`.
#[test]
fn a_long_option_may_be_abbreviated() {
    assert_eq!(parse(&["os.loginType", "--he"]), Ok(Command::Help));
}

#[test]
fn list_shows_defaults_for_a_fresh_installation() {
    let (outcome, output, _) = run_on(Command::List, &Machine::default(), &MemPolicy::accepting());
    outcome.expect("lists");
    assert_eq!(
        output,
        "os.loginType graphical\n\
         os.hostname tairix\n\
         cache.all on\n\
         cache.filesystem auto\n\
         cache.block auto\n\
         cache.transform auto\n\
         cache.semantic auto\n\
         net.ipv4.enabled true\n\
         net.ipv6.enabled true\n\
         net.ipv6.privacy false\n\
         net.tcp.syncookies auto\n\
         net.tcp.keepalive false\n\
         net.tcp.ecn false\n\
         net.sockets.mem auto\n\
         wireless.control seat\n\
         wireless.country world\n\
         wireless.private-address on\n\
         smb.dialect.floor 3.0\n\
         time.servers none\n\
         time.refresh 1d\n\
         time.network on\n\
         time.zone default\n\
         input.mouse.debounce 25\n\
         audio.output auto\n\
         audio.input auto\n\
         audio.level 0dB\n\
         cooling.fan.mode off\n\
         cooling.fan.line none\n\
         cooling.fan.signal active-high\n\
         cooling.fan.start 65\n\
         cooling.fan.hysteresis 10\n",
    );
}

#[test]
fn show_reports_the_stored_value() {
    let machine = Machine::holding(Some("os.loginType graphical\n"), None);
    let (outcome, output, _) = run_on(
        Command::Show("os.loginType"),
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("shows");
    assert_eq!(output, "graphical\n");
}

#[test]
fn the_image_s_settings_stand_until_the_administrator_s_replace_them() {
    let machine = Machine::default();
    machine.layers.borrow_mut().image[slot(SystemConfigFile::System)] =
        Some(String::from("os.loginType text\n"));
    let (outcome, output, _) = run_on(
        Command::Show("os.loginType"),
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("shows");
    assert_eq!(output, "text\n");
}

#[test]
fn set_asks_the_service_and_its_canonical_render_is_what_stands() {
    let machine = Machine::default();
    let (outcome, output, _) = run_on(
        Command::Set(settings_of(&[("os.loginType", "graphical")])),
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("sets");
    let text = machine
        .stored(SystemConfigFile::System)
        .expect("the administrator's layer was written");
    let config = SystemConfig::parse(&text).expect("canonical render parses");
    assert_eq!(config.render_value(Key::LoginType), "graphical");
    assert_eq!(text, config.render(), "rendered by the engine, whole");
    // Nothing goes to stdout on a successful set (the GNU quiet
    // convention).
    assert_eq!(output, "");
}

#[test]
fn setting_a_net_key_applies_it_to_the_running_stack() {
    let policy = MemPolicy::accepting();
    let (outcome, output, errors) = run_on(
        Command::Set(settings_of(&[("net.tcp.ecn", "true")])),
        &Machine::default(),
        &policy,
    );
    outcome.expect("sets");
    // Saving alone would only take effect at the next boot, and the stack
    // holds no filesystem capability to read the document itself.
    let applied = policy.applied.borrow();
    assert_eq!(applied.len(), 1);
    assert!(applied[0].tcp_ecn);
    // The whole policy travels, not just the changed key, so the stack's
    // view can never drift from the document.
    assert!(applied[0].ipv4_enabled && applied[0].ipv6_enabled);
    assert_eq!(output, "", "a delivered change says nothing");
    assert_eq!(errors, "", "and reports no diagnostic");
}

#[test]
fn the_running_stack_is_told_the_document_the_service_wrote() {
    // The image shipped ECN on; the administrator's first change starts
    // from that document, so what reaches the stack carries it too.
    let machine = Machine::default();
    machine.layers.borrow_mut().image[slot(SystemConfigFile::System)] =
        Some(String::from("net.tcp.ecn true\n"));
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(&[("net.ipv6.privacy", "true")], &machine, &policy);
    outcome.expect("sets");
    let applied = policy.applied.borrow();
    assert_eq!(applied.len(), 1);
    assert!(
        applied[0].tcp_ecn,
        "the image's setting stands in what was written"
    );
    assert!(applied[0].ipv6_privacy);
}

#[test]
fn setting_a_non_net_key_leaves_the_stack_alone() {
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(&[("os.loginType", "text")], &Machine::default(), &policy);
    outcome.expect("sets");
    assert!(
        policy.applied.borrow().is_empty(),
        "an os.* key is no business of the network stack"
    );
}

#[test]
fn a_refused_live_apply_keeps_the_saved_setting_and_says_so() {
    let machine = Machine::default();
    // No network stack running (or no CAP_NET_ADMIN): the refusal is an
    // answer about one action, not a failure of the command.
    let (outcome, output, errors) = run_on(
        Command::Set(settings_of(&[("net.ipv6.privacy", "true")])),
        &machine,
        &MemPolicy::refusing(Errno::NotFound),
    );
    outcome.expect("the setting is still saved");
    assert_eq!(
        machine.stored(SystemConfigFile::System).as_deref(),
        Some(
            &*SystemConfig::parse("net.ipv6.privacy true\n")
                .expect("parses")
                .render()
        )
    );
    // Loud, not silent: the operator is told the running stack did not
    // take it and when it will — on the diagnostic stream, so a script
    // parsing stdout is unaffected.
    assert_eq!(output, "", "stdout carries no diagnostic");
    assert!(errors.contains("net.ipv6.privacy"), "{errors}");
    assert!(errors.contains("next boot"), "{errors}");
}

#[test]
fn unknown_key_fails_closed_without_touching_the_store() {
    let machine = Machine::holding(Some("os.loginType text\n"), None);
    let (outcome, _) = set_pairs(&[("os.frob", "on")], &machine, &MemPolicy::accepting());
    assert_eq!(outcome, Err(ConfigureError::UnknownKey));
    assert_eq!(
        machine.stored(SystemConfigFile::System).as_deref(),
        Some("os.loginType text\n"),
        "a refused set changes nothing"
    );
}

#[test]
fn invalid_value_names_the_valid_choices() {
    let machine = Machine::default();
    let (outcome, _) = set_pairs(
        &[("os.loginType", "desktop")],
        &machine,
        &MemPolicy::accepting(),
    );
    let err = outcome.expect_err("refused");
    assert_eq!(err, ConfigureError::InvalidValue(Key::LoginType));
    assert_eq!(
        format!("{err}"),
        "invalid value for os.loginType; valid: text graphical",
    );
    assert!(
        machine.stored(SystemConfigFile::System).is_none(),
        "nothing was written"
    );
}

#[test]
fn a_malformed_store_refuses_a_set_rather_than_merging() {
    let machine = Machine::holding(Some("os.unknownKey what\n"), None);
    let (outcome, _) = set_pairs(
        &[("os.loginType", "text")],
        &machine,
        &MemPolicy::accepting(),
    );
    let err = outcome.expect_err("refused");
    assert!(
        matches!(err, ConfigureError::Malformed(refusal) if refusal.line == Some(1)),
        "the refusal names the line it was raised at: {err:?}"
    );
    assert_eq!(
        machine.stored(SystemConfigFile::System).as_deref(),
        Some("os.unknownKey what\n"),
        "the malformed document is left untouched"
    );
}

#[test]
fn store_errors_surface_with_their_errno() {
    let mut machine = Machine::default();
    machine.read_refusal[slot(SystemConfigFile::System)] = Some(Errno::MediumError);
    let (outcome, _, _) = run_on(Command::List, &machine, &MemPolicy::accepting());
    assert_eq!(
        outcome,
        Err(ConfigureError::Read(
            SystemConfigFile::System,
            Errno::MediumError
        ))
    );

    let mut machine = Machine::default();
    machine.change_refusal[slot(SystemConfigFile::System)] = Some(Errno::PermissionDenied);
    let (outcome, _) = set_pairs(
        &[("os.loginType", "graphical")],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::Write(
            SystemConfigFile::System,
            Errno::PermissionDenied
        ))
    );
    assert_eq!(
        format!(
            "{}",
            ConfigureError::Write(SystemConfigFile::System, Errno::PermissionDenied)
        ),
        "the machine settings were not changed: permission denied"
    );
}

#[test]
fn help_falls_back_to_the_usage_banner_without_documents() {
    let (outcome, output, _) = run_on(Command::Help, &Machine::default(), &MemPolicy::accepting());
    outcome.expect("help renders");
    assert_eq!(output, format!("{USAGE}\n"));
}

/// Every locale's Help document names the settings this registry
/// defines and the reserved short-help switches (`plans/APPS.md`): the
/// key tokens are language-neutral, so each translated document must
/// carry the same keys as the canonical one. The documents are read
/// from the bundle's own on-disk `Help/` tree — the single source the
/// image builder plants — never a copy embedded in this crate.
#[test]
fn help_documents_the_registry_keys_and_switches() {
    use std::fs;

    let help_root = format!("{}/Help", env!("CARGO_MANIFEST_DIR"));
    for locale in tairix_help::REQUIRED_LOCALES {
        let path = format!("{help_root}/{locale}/configure.md");
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        for token in ["`os.loginType`", "`-h, -?`"] {
            assert!(
                text.contains(token),
                "{locale}/configure.md must document {token}"
            );
        }
        for key in Key::ALL {
            assert!(
                text.contains(key.name()),
                "{locale}/configure.md must document {}",
                key.name()
            );
        }
    }
}

#[test]
fn several_pairs_are_applied_to_one_rendered_document() {
    // What makes a settings surface's Apply atomic: the whole change is
    // one request, so the document is never left holding half of it.
    let machine = Machine::default();
    let (outcome, _) = set_pairs(
        &[
            ("os.loginType", "text"),
            ("cache.all", "off"),
            ("cache.block", "off"),
        ],
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("sets");
    let text = machine.stored(SystemConfigFile::System).expect("written");
    let config = SystemConfig::parse(&text).expect("parses");
    assert_eq!(config.login_type, tairix_sysconfig::LoginType::Text);
    assert_eq!(config.cache_all, tairix_sysconfig::Switch::Off);
    assert_eq!(config.cache_block, tairix_sysconfig::CacheMode::Off);
}

#[test]
fn a_refused_pair_changes_nothing_at_all() {
    // Checked against the documents before the service is asked, so a
    // later bad pair cannot leave the earlier ones standing.
    let machine = Machine::holding(Some("os.loginType graphical\n"), None);
    for pairs in [
        [("cache.all", "off"), ("no.such.key", "x")],
        [("cache.all", "off"), ("cache.block", "wat")],
    ] {
        let (refused, _) = set_pairs(&pairs, &machine, &MemPolicy::accepting());
        assert!(refused.is_err());
        assert_eq!(
            machine.stored(SystemConfigFile::System).as_deref(),
            Some("os.loginType graphical\n")
        );
    }
}

/// One managed interface, spelled the way the store holds it.
const ONE_INTERFACE: &str = "wan.kind ethernet\n\
     wan.match.mac 02:00:00:00:00:01\n\
     wan.ipv4.method static\n\
     wan.ipv4.address 10.0.0.7/24\n\
     wan.ipv4.gateway 10.0.0.1\n";

#[test]
fn list_states_both_registries_flat_first() {
    let (outcome, text, _) = run_on(
        Command::List,
        &Machine::network(ONE_INTERFACE),
        &MemPolicy::accepting(),
    );
    outcome.expect("lists");
    let (flat, interfaces) = text
        .split_once("wan.kind")
        .expect("the per-interface lines follow the flat registry");
    // Every flat key, defaults included, and no interface line among
    // them.
    for key in Key::ALL {
        assert!(flat.contains(key.name()), "{} missing: {flat}", key.name());
    }
    assert!(!flat.contains("wan."), "an interface line came first");
    // Then only the keys the document actually holds — that registry
    // has no defaults to print.
    assert!(
        interfaces.contains("wan.ipv4.address 10.0.0.7/24"),
        "{interfaces}"
    );
    assert!(!interfaces.contains("wan.mtu"), "an unset key was printed");
}

#[test]
fn a_listing_by_a_caller_who_may_not_read_the_addressing_says_what_is_missing() {
    // An unelevated caller's listing: the machine settings, and the
    // refusal stated rather than the run failing over it.
    let mut machine = Machine::network(ONE_INTERFACE);
    machine.read_refusal[slot(SystemConfigFile::Network)] = Some(Errno::PermissionDenied);
    let (outcome, text, diagnostics) = run_on(Command::List, &machine, &MemPolicy::accepting());
    outcome.expect("the machine settings still list");
    assert!(text.contains("os.loginType graphical"), "{text}");
    assert!(!text.contains("wan."), "{text}");
    assert!(
        diagnostics.contains("network settings are not shown"),
        "{diagnostics}"
    );

    // Any other refusal is the listing's own failure.
    machine.read_refusal[slot(SystemConfigFile::Network)] = Some(Errno::MediumError);
    let (outcome, _, _) = run_on(Command::List, &machine, &MemPolicy::accepting());
    assert_eq!(
        outcome,
        Err(ConfigureError::Read(
            SystemConfigFile::Network,
            Errno::MediumError
        ))
    );
}

#[test]
fn show_reads_a_per_interface_key_and_answers_nothing_for_an_unset_one() {
    for (key, want) in [
        ("wan.ipv4.address", "10.0.0.7/24\n"),
        ("wan.kind", "ethernet\n"),
        // Unset, and on a declared interface: the document holds only
        // what was written, so there is no value and none is invented.
        ("wan.mtu", "\n"),
        // An interface the document never declared, likewise.
        ("lan0.ipv4.address", "\n"),
    ] {
        let (outcome, output, _) = run_on(
            Command::Show(key),
            &Machine::network(ONE_INTERFACE),
            &MemPolicy::accepting(),
        );
        outcome.expect("shows");
        assert_eq!(output, want, "{key}");
    }
}

#[test]
fn a_name_in_neither_registry_is_refused() {
    for key in ["wan.nonsense", "nonsense", "wan..kind", ".kind"] {
        let (outcome, _, _) = run_on(
            Command::Show(key),
            &Machine::network(ONE_INTERFACE),
            &MemPolicy::accepting(),
        );
        assert_eq!(outcome, Err(ConfigureError::UnknownKey), "{key}");
    }
}

#[test]
fn the_two_registries_name_nothing_in_common() {
    // An interface alias is operator-chosen text, so `net` is a legal
    // one and `net.<suffix>` could in principle collide with a machine
    // key. Pinned here rather than left to the accident that none does
    // today: a new key on either side that collided would be resolved
    // by the flat registry and the interface key made unreachable.
    for key in Key::ALL {
        assert!(
            tairix_netconfig::resolve_name(key.name()).is_err(),
            "{} reads as an interface key too",
            key.name()
        );
    }
}

#[test]
fn a_refused_or_malformed_network_store_fails_closed_and_says_which() {
    let mut machine = Machine::network(ONE_INTERFACE);
    machine.read_refusal[slot(SystemConfigFile::Network)] = Some(Errno::PermissionDenied);
    let (refused, _, _) = run_on(Command::Show("wan.mtu"), &machine, &MemPolicy::accepting());
    assert_eq!(
        refused,
        Err(ConfigureError::Read(
            SystemConfigFile::Network,
            Errno::PermissionDenied
        ))
    );
    assert_eq!(
        format!("{}", refused.expect_err("refused")),
        "cannot read the network settings: permission denied"
    );

    let (malformed, _, _) = run_on(
        Command::Show("wan.mtu"),
        &Machine::network("wan.nonsense 1\n"),
        &MemPolicy::accepting(),
    );
    assert!(matches!(
        malformed,
        Err(ConfigureError::NetworkMalformed(_))
    ));
}

#[test]
fn setting_a_per_interface_key_writes_the_network_store_and_applies_it() {
    let machine = Machine::network(ONE_INTERFACE);
    let policy = MemPolicy::accepting();
    let (outcome, notice) = set_pairs(&[("wan.mtu", "9000")], &machine, &policy);
    outcome.expect("sets");
    assert!(notice.is_empty(), "nothing was deferred: {notice}");

    let stored = machine.stored_network();
    assert!(stored.contains("wan.mtu 9000"), "{stored}");
    // The document is rendered whole, so what was already there stays.
    assert!(stored.contains("wan.ipv4.address 10.0.0.7/24"), "{stored}");
    // The machine configuration names nothing this invocation set, so it
    // is not changed at all.
    assert!(
        machine.stored(SystemConfigFile::System).is_none(),
        "an untouched document was rewritten"
    );
    assert_eq!(policy.pushed(), alloc::vec![String::from("wan")]);
    assert!(policy.applied.borrow().is_empty(), "no net.* policy pushed");
}

#[test]
fn the_first_change_keeps_every_interface_the_image_shipped() {
    // The administrator's layer replaces the image's whole, so a change
    // made to anything but the image's document would drop the rest.
    let machine = Machine::default();
    machine.layers.borrow_mut().image[slot(SystemConfigFile::Network)] = Some(String::from(
        "wan.match.mac 02:00:00:00:00:01\nwan.ipv4.method dhcp\n\
         vwan.match.mac 02:00:00:00:00:02\nvwan.ipv4.method dhcp\n",
    ));
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(&[("wan.mtu", "1400")], &machine, &policy);
    outcome.expect("sets");
    let stored = machine.stored_network();
    assert!(stored.contains("wan.mtu 1400"), "{stored}");
    assert!(stored.contains("vwan.ipv4.method dhcp"), "{stored}");
    assert_eq!(policy.pushed(), alloc::vec![String::from("wan")]);
}

/// The audio service holds no filesystem capability, so a saved
/// `audio.*` change is the next boot's, and the operator is told where
/// the running machine is changed instead.
#[test]
fn a_saved_audio_key_says_when_it_applies() {
    let machine = Machine::network(ONE_INTERFACE);
    let (outcome, notice) = set_pairs(
        &[("audio.level", "-6dB")],
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("sets");
    assert!(
        machine
            .stored(SystemConfigFile::System)
            .is_some_and(|text| text.contains("audio.level -6dB")),
        "saved"
    );
    assert_eq!(
        notice,
        "audio.level: saved; it applies at next boot, and `audioctl` changes the running \
         machine\n"
    );
    let (_, quiet) = set_pairs(
        &[("cache.all", "off")],
        &Machine::network(ONE_INTERFACE),
        &MemPolicy::accepting(),
    );
    assert!(quiet.is_empty(), "{quiet}");
}

#[test]
fn the_empty_value_unsets_a_key_and_moves_an_interface_to_dhcp() {
    let machine = Machine::network(ONE_INTERFACE);
    let policy = MemPolicy::accepting();
    // Neither half of this is a consistent document on its own, in
    // either order, which is why the whole invocation is one change.
    let (outcome, _) = set_pairs(
        &[
            ("wan.ipv4.method", "dhcp"),
            ("wan.ipv4.address", ""),
            ("wan.ipv4.gateway", ""),
        ],
        &machine,
        &policy,
    );
    outcome.expect("sets");
    let stored = machine.stored_network();
    assert!(stored.contains("wan.ipv4.method dhcp"), "{stored}");
    assert!(!stored.contains("wan.ipv4.address"), "{stored}");
    assert!(!stored.contains("wan.ipv4.gateway"), "{stored}");
    assert_eq!(policy.pushed(), alloc::vec![String::from("wan")]);
}

#[test]
fn a_set_that_would_leave_the_network_document_inconsistent_writes_nothing() {
    let machine = Machine::network(ONE_INTERFACE);
    // Static addressing with the address taken away is exactly what the
    // parser refuses, so it is refused here rather than written.
    let (outcome, _) = set_pairs(
        &[("wan.ipv4.address", "")],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::NetworkInconsistent(
            tairix_netconfig::ConfigError::InconsistentInterface
        ))
    );
    assert_eq!(
        machine.stored_network(),
        ONE_INTERFACE,
        "the store is untouched"
    );
}

#[test]
fn an_invalid_per_interface_value_names_the_choices_and_changes_nothing() {
    let machine = Machine::network(ONE_INTERFACE);
    let (outcome, _) = set_pairs(
        &[("wan.ipv4.method", "sometimes")],
        &machine,
        &MemPolicy::accepting(),
    );
    let text = outcome.expect_err("refused").to_string();
    for value in tairix_netconfig::Ipv4Method::VALUES {
        assert!(text.contains(value), "{text}");
    }
    assert_eq!(
        machine.stored_network(),
        ONE_INTERFACE,
        "the store is untouched"
    );
}

#[test]
fn a_malformed_alias_states_the_engine_refusal_rather_than_a_value_one() {
    let (outcome, _) = set_pairs(
        &[("wan.bond.primary", "-bad")],
        &Machine::default(),
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::InterfaceRefused(
            IfaceKey::BondPrimary,
            tairix_netconfig::ConfigError::InvalidInterfaceName
        ))
    );
}

#[test]
fn one_invocation_may_set_both_registries() {
    let machine = Machine::network(ONE_INTERFACE);
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(
        &[("net.ipv6.enabled", "false"), ("wan.mtu", "1400")],
        &machine,
        &policy,
    );
    outcome.expect("sets");
    assert!(
        machine
            .stored(SystemConfigFile::System)
            .unwrap_or_default()
            .contains("net.ipv6.enabled false"),
        "the machine configuration was not written"
    );
    assert!(machine.stored_network().contains("wan.mtu 1400"));
    // Both halves reach the running stack, each over its own message.
    assert_eq!(policy.applied.borrow().len(), 1);
    assert_eq!(policy.pushed(), alloc::vec![String::from("wan")]);
}

#[test]
fn only_the_interfaces_the_edit_changed_are_pushed() {
    let two = "wan.match.mac 02:00:00:00:00:01\n\
               wan.mtu 1500\n\
               lan.match.mac 02:00:00:00:00:02\n\
               lan.mtu 1500\n";
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(&[("wan.mtu", "9000")], &Machine::network(two), &policy);
    outcome.expect("sets");
    assert_eq!(
        policy.pushed(),
        alloc::vec![String::from("wan")],
        "an untouched interface was reconfigured"
    );
}

#[test]
fn a_refused_interface_apply_keeps_the_saved_setting_and_says_so() {
    let machine = Machine::network(ONE_INTERFACE);
    let (outcome, notice) = set_pairs(
        &[("wan.mtu", "9000")],
        &machine,
        &MemPolicy::refusing(Errno::PermissionDenied),
    );
    outcome.expect("the change was saved");
    assert!(
        machine.stored_network().contains("wan.mtu 9000"),
        "still saved"
    );
    assert!(notice.contains("wan"), "{notice}");
    assert!(notice.contains("next boot"), "{notice}");
}

#[test]
fn an_interface_the_edit_removed_is_reported_as_still_running() {
    let machine = Machine::network(ONE_INTERFACE);
    let policy = MemPolicy::accepting();
    // Clearing every key drops the interface from the document. The
    // stack's admin surface carries no message that retires one, so the
    // tool says so rather than implying the machine is now unaddressed.
    let (outcome, notice) = set_pairs(
        &[
            ("wan.kind", ""),
            ("wan.match.mac", ""),
            ("wan.ipv4.method", ""),
            ("wan.ipv4.address", ""),
            ("wan.ipv4.gateway", ""),
        ],
        &machine,
        &policy,
    );
    outcome.expect("sets");
    assert!(
        !machine.stored_network().contains("wan."),
        "{}",
        machine.stored_network()
    );
    assert!(notice.contains("wan: removed"), "{notice}");
    assert!(policy.pushed().is_empty(), "nothing to push");
}

#[test]
fn an_interface_with_no_hardware_identity_is_saved_and_the_refusal_stated() {
    let machine = Machine::default();
    let (outcome, notice) = set_pairs(&[("lan.mtu", "1400")], &machine, &MemPolicy::accepting());
    outcome.expect("sets");
    assert!(machine.stored_network().contains("lan.mtu 1400"));
    assert!(notice.contains("match.mac"), "{notice}");
}

#[test]
fn a_refused_network_write_surfaces_and_leaves_the_stack_alone() {
    let mut machine = Machine::default();
    machine.change_refusal[slot(SystemConfigFile::Network)] = Some(Errno::PermissionDenied);
    let policy = MemPolicy::accepting();
    let (outcome, _) = set_pairs(&[("lan.mtu", "1400")], &machine, &policy);
    assert_eq!(
        outcome,
        Err(ConfigureError::Write(
            SystemConfigFile::Network,
            Errno::PermissionDenied
        ))
    );
    assert!(
        policy.pushed().is_empty(),
        "a change that was not saved must not be applied"
    );
}

#[test]
fn an_interface_already_unbindable_is_not_reported_as_this_run_s_news() {
    // `lan` was already saved without a hardware identity. An edit to a
    // different interface has not touched it, so calling it "saved"
    // would claim the run had.
    let machine = Machine::network("lan.mtu 1400\nwan.match.mac 02:00:00:00:00:01\n");
    let (outcome, notice) = set_pairs(&[("wan.mtu", "9000")], &machine, &MemPolicy::accepting());
    outcome.expect("sets");
    assert!(!notice.contains("lan"), "{notice}");
}

#[test]
fn a_half_landed_cross_store_write_says_which_half_stands() {
    let mut machine = Machine::default();
    machine.change_refusal[slot(SystemConfigFile::Network)] = Some(Errno::PermissionDenied);
    let (outcome, notice) = set_pairs(
        &[
            ("net.ipv6.enabled", "false"),
            ("wan.match.mac", "02:00:00:00:00:01"),
        ],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::Write(
            SystemConfigFile::Network,
            Errno::PermissionDenied
        ))
    );
    assert!(
        machine.stored(SystemConfigFile::System).is_some(),
        "the machine half landed"
    );
    assert!(notice.contains("machine settings were saved"), "{notice}");
}

#[test]
fn shares_are_set_whole_shown_and_listed_with_their_names_as_values() {
    let machine = Machine::default();
    let (outcome, _) = set_pairs(
        &[
            ("share.photos.name", "Family Photos"),
            ("share.photos.path", "/Users/ada/Pictures"),
            ("share.photos.group.100", "ro"),
        ],
        &machine,
        &MemPolicy::accepting(),
    );
    outcome.expect("a whole share is added");
    let stored = machine
        .stored(SystemConfigFile::Sharing)
        .expect("the shares document was written");
    let shares = tairix_shareconfig::SharesConfig::parse(&stored).expect("its render");
    assert_eq!(
        shares
            .share_named("FAMILY PHOTOS")
            .map(tairix_shareconfig::Share::id),
        Some("photos")
    );

    let (shown, out, _) = run_on(
        Command::Show("share.photos.name"),
        &machine,
        &MemPolicy::accepting(),
    );
    shown.expect("shown");
    assert_eq!(out, "Family Photos\n");
    let (listed, out, _) = run_on(Command::List, &machine, &MemPolicy::accepting());
    listed.expect("listed");
    assert!(out.contains("share.photos.name Family Photos\n"), "{out}");
    assert!(out.contains("share.photos.group.100 ro\n"), "{out}");
}

#[test]
fn a_refused_share_value_names_its_choices_and_half_a_share_writes_nothing() {
    let machine = Machine::default();
    let (outcome, _) = set_pairs(
        &[
            ("share.photos.name", "Photos"),
            ("share.photos.path", "/Users/ada/Pictures"),
            ("share.photos.others", "all"),
        ],
        &machine,
        &MemPolicy::accepting(),
    );
    let refused = outcome.expect_err("refused");
    assert!(
        format!("{refused}").contains("invalid value for share others; valid: none ro rw"),
        "{refused}"
    );
    let (outcome, _) = set_pairs(
        &[("share.photos.name", "Photos")],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::SharesInconsistent(
            tairix_shareconfig::ConfigError::IncompleteShare
        ))
    );
    assert_eq!(
        machine.stored(SystemConfigFile::Sharing),
        None,
        "nothing written"
    );
}

#[test]
fn a_change_refused_after_another_document_landed_says_which_stands() {
    let mut machine = Machine::default();
    machine.change_refusal[slot(SystemConfigFile::Sharing)] = Some(Errno::PermissionDenied);
    let (outcome, notice) = set_pairs(
        &[
            ("net.ipv6.enabled", "false"),
            ("share.photos.name", "Photos"),
            ("share.photos.path", "/Users/ada/Pictures"),
        ],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(
        outcome,
        Err(ConfigureError::Write(
            SystemConfigFile::Sharing,
            Errno::PermissionDenied
        ))
    );
    assert!(
        notice.contains("the machine settings were saved; the shared folders were not"),
        "{notice}"
    );
}

#[test]
fn no_interface_key_reads_as_a_share_key_so_an_interface_may_be_named_share() {
    for key in IfaceKey::ALL {
        let name = format!("share.{}", key.name());
        assert!(
            tairix_shareconfig::resolve_name(&name).is_err(),
            "{name} reads as a share key too"
        );
    }
    for key in Key::ALL {
        assert!(
            tairix_shareconfig::resolve_name(key.name()).is_err(),
            "{} reads as a share key too",
            key.name()
        );
    }
}

#[test]
fn the_same_interface_key_named_twice_is_a_usage_error() {
    let machine = Machine::network(ONE_INTERFACE);
    let (outcome, _) = set_pairs(
        &[("wan.mtu", "1400"), ("wan.mtu", "9000")],
        &machine,
        &MemPolicy::accepting(),
    );
    assert_eq!(outcome, Err(ConfigureError::Usage));
    assert_eq!(machine.stored_network(), ONE_INTERFACE);
    // The same key on two interfaces is two settings, not a repeat.
    let (outcome, _) = set_pairs(
        &[("wan.mtu", "1400"), ("lan.mtu", "9000")],
        &Machine::network(ONE_INTERFACE),
        &MemPolicy::accepting(),
    );
    outcome.expect("two interfaces, two settings");
}

#[test]
fn an_expectation_rides_on_the_setting_it_names() {
    assert_eq!(
        parse(&[
            "smb.dialect.floor",
            "3.0",
            "--expect",
            "smb.dialect.floor=3.1.1",
            "wan.mtu",
            "1400",
            "--expect=wan.mtu=",
        ]),
        Ok(Command::Set(alloc::vec![
            Setting::new("smb.dialect.floor", "3.0").expecting("3.1.1"),
            Setting::new("wan.mtu", "1400").expecting(""),
        ]))
    );
    for refused in [
        &["cache.all", "on", "--expect", "cache.page=on"][..],
        &[
            "cache.all",
            "on",
            "--expect",
            "cache.all=off",
            "--expect=cache.all=on",
        ],
        &["cache.all", "on", "--expect", "cache.all"],
        &["cache.all", "--expect", "cache.all=on"],
        &["--expect", "cache.all=on"],
    ] {
        assert_eq!(parse(refused), Err(ConfigureError::Usage), "{refused:?}");
    }
}

#[test]
fn a_change_against_a_value_since_moved_names_what_moved_and_writes_nothing() {
    let machine = Machine::holding(Some("smb.dialect.floor 3.1.1\n"), None);
    let policy = MemPolicy::accepting();
    let stale = alloc::vec![Setting::new("smb.dialect.floor", "3.0").expecting("3.0.2")];
    let (outcome, _, _) = run_on(Command::Set(stale), &machine, &policy);
    let err = outcome.expect_err("refused");
    assert_eq!(
        err,
        ConfigureError::Moved(
            SystemConfigFile::System,
            alloc::vec![(String::from("smb.dialect.floor"), String::from("3.1.1"))]
        )
    );
    assert_eq!(
        err.to_string(),
        "the machine settings were not changed: another change landed first: \
         smb.dialect.floor is now \"3.1.1\""
    );
    assert_eq!(
        machine.stored(SystemConfigFile::System).as_deref(),
        Some("smb.dialect.floor 3.1.1\n")
    );
    let current = alloc::vec![Setting::new("smb.dialect.floor", "3.0").expecting("3.1.1")];
    let (outcome, _, _) = run_on(Command::Set(current), &machine, &policy);
    outcome.expect("made against what stands");
}

#[test]
fn the_command_line_grammar_admits_pairs_and_refuses_a_lone_key() {
    assert_eq!(
        parse(&["os.loginType", "text", "cache.all", "off"]),
        Ok(Command::Set(settings_of(&[
            ("os.loginType", "text"),
            ("cache.all", "off")
        ])))
    );
    // An odd operand past the first leaves a key with no value.
    assert_eq!(
        parse(&["os.loginType", "text", "cache.all"]),
        Err(ConfigureError::Usage)
    );
    // And a key named twice has two intents for one setting.
    assert_eq!(
        parse(&["cache.all", "on", "cache.all", "off"]).map(|command| run_on(
            command,
            &Machine::default(),
            &MemPolicy::accepting()
        )
        .0),
        Ok(Err(ConfigureError::Usage))
    );
}
