//! The PID 1 startup configuration: the minimal, fail-closed description of
//! what `init` does the instant it reaches user mode (`plans/PI.md` P6b).
//!
//! When the kernel spawns PID 1 into EL0 (`plans/PI.md` P6c) the `init`
//! program's first act is to learn what it should do. That intent is data, not
//! code: a small text [`StartupConfig`] that today says only "open the console
//! and start the user in a shell" ([`DEFAULT_CONFIG`]). Keeping it as parsed
//! configuration — rather than hard-coding the two actions — is what lets the
//! later stages (`plans/PI.md` P6e and beyond) grow the boot sequence without
//! editing `init`'s control flow.
//!
//! The config text is **untrusted input**: it is the
//! first thing a freshly spawned program parses, so the parser is
//! allocation-free, borrows from the caller's text rather than copying, and
//! **fails closed** ([`ConfigError`]) on anything it does not understand — an
//! unknown directive, a duplicate, a missing or malformed argument, or a
//! config that omits a required directive. A surprising or partial startup
//! configuration never boots a surprising system.
//!
//! # Grammar
//!
//! The text is a sequence of lines. A `#` begins a comment that runs to the
//! end of the line; blank lines and comment-only lines are ignored. Every
//! other line is a directive: a keyword optionally followed by whitespace and
//! a single argument. Three directives are defined:
//!
//! * `console` — open the system console so the banner and later output have
//!   somewhere to go. Takes no argument.
//! * `session <path> <account>` — the absolute path of the program `init`
//!   launches as the user's session (the login service, today) and the
//!   compiled-in system account it runs as. Required exactly once.
//! * `service <path> <account>` — the absolute path of a long-running system
//!   service `init` launches once at startup and supervises for the life of
//!   the system, and the compiled-in system account it runs as. Optional and
//!   **repeatable**, up to [`MAX_SERVICES`]; the directives' order is the
//!   launch order. These are the irreducible **bootstrap floor**: services
//!   the machine needs before the registration store can mean anything, so
//!   enrolment does not govern them.
//! * `enrolled <path> <account>` — the same, for a service the **enrolment
//!   record** governs. It is registered only if the effective enrolment (the
//!   image's layer with the administrator's overrides applied) enables it, so
//!   an administrator can turn it off durably. Optional and **repeatable**,
//!   up to [`MAX_ENROLLED_SERVICES`].
//! * `ondemand <path> <account>` — a service that is **registered but not
//!   started**: it is activated only when a client asks the manager to
//!   connect to it, and stops again once it has been idle for its linger.
//!   Optional and **repeatable**, up to [`MAX_ONDEMAND_SERVICES`].
//!   Such a service is necessarily `notify`-ready: what a connecting client
//!   waits for is the service's endpoint being answerable, and only the
//!   service knows when it has bound it — treating a successful spawn as
//!   readiness would hand the client an endpoint that does not exist yet.
//!
//! A `service`, `enrolled`, or `ondemand` directive may carry trailing
//! `key=value` options after its account; a `session` carries none. Nine are
//! defined:
//!
//! * `class=<word>` — what kind of service it is, for a surface listing a kind
//!   (`sharing`: a service other computers reach); a word of the service-name
//!   alphabet.
//! * `default=off` — on an `enrolled` line only: the service is known and may
//!   be enabled, but the image's own layer does not enable it, so it runs only
//!   once an administrator does.
//! * `watchdog=<n>s` — the liveness interval the manager holds the service
//!   to, in whole seconds. A service that declares one must renew its
//!   heartbeat (`tairix_rt::servicenotice`) or be force-restarted as
//!   wedged. Whole seconds because a watchdog measures a service having
//!   stopped making progress, not latency, and the `s` is required so the
//!   unit can never be misread.
//! * `restart=never|on-failure|always` — what the manager does when the
//!   service exits without being asked to.
//! * `requires=<condition>[,<condition>…]` — the named readiness conditions
//!   ([`ReadyCondition`]) the service runs only while: it starts once all
//!   hold, and is stopped, to start again, when one is withdrawn.
//! * `provides=<condition>[,<condition>…]` — the conditions the service
//!   establishes. A provider is `notify`-ready: what it provides holds from
//!   its readiness announcement until it stops being ready, never from a
//!   spawn that has established nothing.
//! * `ready_within=<n>s` — how long a `notify` start may take to announce
//!   readiness before it is forced down as having failed, in whole seconds;
//!   90 unless declared. Declared for an `immediate` service it is a
//!   contradiction.
//! * `ready=immediate|notify` — whether a successful spawn is readiness or
//!   the service announces it. A service whose readiness is something only it
//!   can observe — an endpoint bound, the hardware it found settled — is
//!   `notify`; a provider and an `ondemand` service are `notify` without
//!   saying so, and declaring either `immediate` is a contradiction.
//! * `after=<service>[,<service>…]` — the services, each declared by an
//!   earlier `service` or `enrolled` directive, this one is started after:
//!   once each has settled — announced readiness, ended, failed for good, or
//!   had its readiness window close. An order, not a requirement — one that
//!   fails releases it — so a service that asks a `notify` one something as it
//!   starts is never started before that one answers, and is never held down
//!   by its failure; an order after an `immediate` one is an order after its
//!   spawn. Naming only earlier
//!   directives keeps every order acyclic; an `ondemand` service starts when a
//!   client asks, so ordering one is a contradiction, and a service that
//!   `requires=` a condition may never start, so it cannot be followed.
//!
//! Each defaults to off (no class, no watchdog, `never`, no conditions,
//! `immediate`, no order, enabled by the image).
//! An unknown option or value, a repeated option or condition, contradictory
//! options, or an option on a `session` refuses the whole config rather than
//! being ignored: a misspelled liveness interval that silently meant
//! "unwatched" would disable a defence without saying so, and a second
//! `requires=` that silently replaced the first would drop a gate.
//!
//! This is the floor's own description, which is the one place a floor
//! service's unit metadata has ever lived; a *discovered* bundle carries
//! these in its own signed manifest (`tairix_abi::ServiceUnit`) instead, so
//! there is no second source of truth.
//!
//! Every `session`/`service` directive names its account, and the parser
//! resolves the name onto its uid **at parse time** through the compiled-in
//! system identity (`tairix_users::system_account_uid`) — no volume, no
//! syscall, no waiting. A directive naming an unknown account rejects the
//! whole config ([`ConfigError::UnknownAccount`]): nothing is spawned from a
//! config whose identities cannot all be resolved (fail closed). PID 1 then
//! spawns each entry with that concrete `target_uid`, so every service runs
//! as its own unprivileged service account from its first instruction
//! (`plans/USERS.md`).

use core::fmt;
use core::str::SplitWhitespace;

use tairix_abi::{Duration64, ReadinessKind, ReadyCondition, RestartPolicy};
use tairix_util::conf::strip_comment;

/// Maximum length, in bytes, of a startup config text [`StartupConfig::parse`]
/// will consider. A larger input is refused outright ([`ConfigError::TooLong`])
/// rather than scanned — the config `init` carries is tiny, and an
/// unboundedly large one is a defect, not a workload.
pub const MAX_CONFIG_LEN: usize = 4096;

/// The boot service floor: how many `service` directives the compiled-in
/// [`DEFAULT_CONFIG`] declares, and thus the size of the allocation-free
/// array [`StartupConfig::parse`] borrows the parsed service paths into for
/// the no-heap PID 1 (`plans/SPAWN.md` `SP5b` — the userland heap producer is
/// still staged).
///
/// This is a **bound dictated by the floor**, not a hand-picked cap: it is
/// derived from the floor text itself by [`count_keyword_directives`], so
/// adding a `service` directive to [`DEFAULT_CONFIG`] grows the bound with it
/// — the floor can never overrun the array nor be silently truncated by a
/// stale magic number. A config that declares *more* `service` directives
/// than the floor does fails closed ([`ConfigError::TooManyServices`]) rather
/// than overrunning the array; the growable, discovery-registered tier past
/// the floor lands with the userland heap (`plans/NEW-SERVICEMANAGER.md`
/// §3.10).
pub const MAX_SERVICES: usize = count_keyword_directives(DEFAULT_CONFIG, b"service");

/// The enrolment-governed tier's size: how many `enrolled` directives the
/// compiled-in [`DEFAULT_CONFIG`] declares.
///
/// Derived from the floor text exactly as [`MAX_SERVICES`] is, so adding an
/// `enrolled` directive grows the bound with it.
pub const MAX_ENROLLED_SERVICES: usize = count_keyword_directives(DEFAULT_CONFIG, b"enrolled");

/// The on-demand tier's size: how many `ondemand` directives the compiled-in
/// [`DEFAULT_CONFIG`] declares.
///
/// Derived from the floor text exactly as [`MAX_SERVICES`] is, so adding an
/// `ondemand` directive grows the bound with it.
pub const MAX_ONDEMAND_SERVICES: usize = count_keyword_directives(DEFAULT_CONFIG, b"ondemand");

/// The startup configuration compiled into the `init` `Run` binary.
///
/// The session is the login service (`plans/PI.md` P11): every text console
/// sits at a `login:` prompt, and the authenticated account's shell of
/// choice is started by login, never directly by `init`. Later stages
/// replace the compiled-in default with a config read from
/// `/System/Settings` once a filesystem is mounted; the parser does not
/// change.
pub const DEFAULT_CONFIG: &str = "\
# TAIRiX PID 1 startup configuration (plans/PI.md P6b / P11): the console,
# the boot-floor services, the enrolled and on-demand ones, and the login
# session, each under its own service account (plans/USERS.md).
# `sysinfod` announces readiness once its endpoint is bound, and every service
# that asks it something as it starts is ordered after it, so none asks an
# endpoint not yet there, and none is held down if it fails. It restarts on
# failure, since every program's view of the machine is lost while it is down.
# `netstack` and `audiod` start before `devmgr`, which hands them the NIC and
# sound-device channels it binds. `netstack` provides `network-up` once its
# endpoints answer, and is the floor's one watchdog holder: a wedged stack is a
# live process nothing else notices, and thirty seconds is far longer than any
# turn of its loop. `soundd` and `devmgr` announce readiness, which the start
# sound waits on. `confd` and `settingsd` bind straight away and answer a typed
# refusal until the root is mounted, since a headless machine needs both.
# Those whose crash would leave the machine silent, unconfigurable or without
# its `.local` names restart on failure, and so does `devmgr`, without which
# nothing is bound for the rest of the boot; its readiness window is the
# default, which is sized for a large machine's hardware to settle. `timed`, `discoveryd`, `thermald` and
# `smbfs` are `enrolled`, so an administrator's `disable` survives a reboot:
# `timed` restarts on failure, since nothing keeps the clock while it is down;
# `discoveryd` requires `network-up`, so a stack relaunch takes it down and
# brings it back; `thermald` restarts on failure, since the fan's line is
# undriven while it is down; and `smbfs` restarts on failure but does not
# require `network-up`: a stack relaunch drops its connections, which it
# re-establishes, rather than taking every mounted share down with it.
# `smbd` is `enrolled` and ships off: an administrator turns file sharing on,
# in Settings' list of the `sharing` class. Its listeners die with the stack,
# so it requires `network-up`.
# `wland` is `enrolled`, restarts on failure, and holds a watchdog: a wedged
# wireless service is a live process nothing else notices. It announces
# readiness once its rendezvous is bound; the device manager hands it radios
# whenever it comes up.
# `fontd` is `ondemand`: only a graphical consumer wants glyphs, so it starts
# when one asks the manager to connect to it.
console
service /System/Services/sysinfod.app/Run sysinfod restart=on-failure ready=notify
service /System/Services/netstack.app/Run netstack watchdog=30s restart=on-failure provides=network-up
service /System/Services/audiod.app/Run audiod
service /System/Services/soundd.app/Run soundd restart=on-failure ready=notify after=sysinfod
service /System/Services/devmgr.app/Run devmgr restart=on-failure ready=notify after=sysinfod
service /System/Services/seatmgr.app/Run seatmgr
service /System/Services/confd.app/Run confd
service /System/Services/settingsd.app/Run settingsd restart=on-failure ready=notify
enrolled /System/Services/timed.app/Run timed restart=on-failure after=sysinfod
enrolled /System/Services/discoveryd.app/Run discoveryd restart=on-failure requires=network-up
enrolled /System/Services/thermald.app/Run thermald restart=on-failure after=sysinfod
enrolled /System/Services/smbfs.app/Run smbfs restart=on-failure after=sysinfod
enrolled /System/Services/smbd.app/Run smbd restart=on-failure requires=network-up default=off class=sharing
enrolled /System/Services/wland.app/Run wland watchdog=30s restart=on-failure ready=notify
ondemand /System/Services/fontd.app/Run fontd
session /System/Services/login.app/Run login
";

/// Byte capacity of the [`render_banner`] output buffer.
///
/// The banner is bounded by construction: the fixed layout text, a CPU name
/// of at most [`tairix_abi::CPU_NAME_LEN`] (48) bytes — or the fallback's
/// `Unknown `/` processor` text around the longest arch name — and a `u32`
/// core count (at most 10 digits) fit comfortably; 160 bytes leaves honest
/// headroom without a heap. A `Write` overflow is impossible for
/// well-formed inputs and fails closed (truncation refused) rather than
/// corrupting the text.
pub const BANNER_MAX: usize = 160;

/// A bounded, allocation-free `core::fmt::Write` sink over a caller-owned
/// byte buffer. Refuses (fails closed) any write past the buffer's end
/// rather than truncating mid-text.
struct BufWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(core::fmt::Error)?;
        if end > self.buf.len() {
            return Err(core::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Render the startup machine-summary line into `buf`, returning the text.
///
/// The kernel's early-boot RAM self-test already drew the identity line —
/// `TAIRiX <version> <RAM>MiB` — as it verified the installed memory (see
/// `tairix_kernel_core::memtest`), so `init` does **not** repeat the version
/// or the RAM figure. It adds only the processor line beneath it:
///
/// ```text
/// TAIRiX 0.0.0 8192MiB      (drawn by the kernel)
///
/// ARM Cortex-A72, 4 cores   (this line)
/// ```
///
/// A single core reads `1 core`; a kernel that discovered no CPU model
/// reports the honest fallback `Unknown <arch> processor, <n> cores`. Without
/// boot facts there is no machine shape to add, so the banner is empty — the
/// honest output, never a fabricated line. A formatting overflow (impossible
/// for well-formed inputs) equally degrades to empty, fail closed.
pub fn render_banner(facts: Option<tairix_abi::BootFacts>, buf: &mut [u8; BANNER_MAX]) -> &str {
    let mut w = BufWriter { buf, len: 0 };
    let ok = match facts {
        Some(facts) => write_facts_banner(&mut w, &facts).is_ok(),
        // No facts: the kernel already drew the identity line; there is
        // nothing to add.
        None => true,
    };
    if !ok {
        // Fail closed to no line rather than a partial one.
        w.len = 0;
    }
    let len = w.len;
    // The writer only ever copies whole `&str`s, so the text is UTF-8.
    core::str::from_utf8(&buf[..len]).unwrap_or("")
}

/// Write the machine-summary line beneath the kernel's identity line (see
/// [`render_banner`]). The leading blank line separates it from the kernel's
/// RAM line above.
fn write_facts_banner(w: &mut BufWriter<'_>, facts: &tairix_abi::BootFacts) -> core::fmt::Result {
    use core::fmt::Write as _;

    let cores = facts.cpu_count;
    let noun = if cores == 1 { "core" } else { "cores" };
    match facts.cpu_name.as_str() {
        Some(name) => write!(w, "\n{name}, {cores} {noun}\n"),
        None => write!(
            w,
            "\nUnknown {} processor, {cores} {noun}\n",
            facts.arch.name()
        ),
    }
}

/// Why a startup config text was refused.
///
/// Every variant is a fail-closed refusal: [`StartupConfig::parse`] returns it
/// and the caller starts nothing, rather than guess at a malformed intent.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// The config text is longer than [`MAX_CONFIG_LEN`].
    TooLong,
    /// A line names a directive keyword the parser does not define.
    UnknownDirective,
    /// A directive that may appear at most once appeared twice.
    DuplicateDirective,
    /// A directive that takes an argument was given none.
    MissingArgument,
    /// A directive that takes no argument was given one.
    UnexpectedArgument,
    /// A `session` or `service` path was not absolute (did not begin with `/`).
    NotAbsolutePath,
    /// A `session` or `service` directive named no account.
    MissingAccount,
    /// A `session` or `service` directive named an account outside the
    /// compiled-in system identity, so no uid can be resolved for it.
    UnknownAccount,
    /// The required `console` directive was absent.
    ConsoleRequired,
    /// The required `session` directive was absent.
    SessionRequired,
    /// More than [`MAX_SERVICES`] `service` directives were declared.
    TooManyServices,
    /// A directive's `watchdog=<n>s` or `ready_within=<n>s` option was not a
    /// non-zero whole-second count.
    MalformedInterval,
    /// A directive carried a trailing token that is not a `key=value`
    /// option, names an option the parser does not define for it, or gives
    /// one an unknown value.
    UnknownOption,
    /// A directive named the same option, or the same condition within one
    /// option, twice.
    RepeatedOption,
    /// A directive's options contradict each other or its directive: an
    /// `immediate` provider or `ondemand` service, an ordered `ondemand`
    /// service, a `ready_within=` on a service that is not `notify`-ready, or
    /// an order naming a service that waits on a condition.
    ConflictingOptions,
    /// An `after=` option named a service no earlier `service` or `enrolled`
    /// directive declares.
    UndeclaredOrder,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::TooLong => "startup config exceeds the maximum length",
            Self::UnknownDirective => "startup config names an unknown directive",
            Self::DuplicateDirective => "startup config repeats a single-use directive",
            Self::MissingArgument => "a startup directive is missing its argument",
            Self::UnexpectedArgument => "a startup directive was given an unexpected argument",
            Self::NotAbsolutePath => "a startup path argument is not absolute",
            Self::MissingAccount => "a startup directive names no account",
            Self::UnknownAccount => "a startup directive names an unknown system account",
            Self::ConsoleRequired => "startup config omits the required `console` directive",
            Self::SessionRequired => "startup config omits the required `session` directive",
            Self::TooManyServices => "startup config declares too many `service` directives",
            Self::MalformedInterval => "a startup directive's interval option is malformed",
            Self::UnknownOption => "a startup directive names an unknown option",
            Self::RepeatedOption => "a startup directive repeats an option",
            Self::ConflictingOptions => "a startup directive's options contradict each other",
            Self::UndeclaredOrder => {
                "a startup directive is ordered after a service not declared before it"
            }
        };
        f.write_str(message)
    }
}

/// One validated launch entry: the program path, the uid of the
/// compiled-in system account it runs as, and its unit metadata — all
/// resolved at parse time.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Launch<'a> {
    /// The absolute path of the program to launch.
    pub path: &'a str,
    /// The concrete `target_uid` the entry is spawned with — the
    /// compiled-in system account the directive named.
    pub uid: u32,
    /// The liveness interval the manager holds the service to, or
    /// [`Duration64::ZERO`] when the directive declared none (the default:
    /// the service is not watched and renews nothing).
    pub watchdog: Duration64,
    /// What the manager does when the service exits without being asked
    /// to. Defaults to [`RestartPolicy::Never`]: a service comes back only
    /// when its own description asks for it.
    pub restart: RestartPolicy,
    /// The conditions the service runs only while.
    pub requires: Conditions,
    /// The conditions the service establishes by announcing readiness.
    pub provides: Conditions,
    /// How the service reaches readiness.
    pub readiness: ReadinessKind,
    /// How long a `notify` start may take to announce readiness.
    pub ready_within: Duration64,
    /// The comma-separated names of the services it is started after, empty
    /// for none.
    pub after: &'a str,
    /// Whether the image's own enrolment layer enables it: `false` for an
    /// `enrolled` line declaring `default=off`.
    pub enabled_by_default: bool,
    /// The kind of service it is, empty for none.
    pub class: &'a str,
}

impl<'a> Launch<'a> {
    /// The entry a directive declaring no option parses to.
    #[must_use]
    pub const fn plain(path: &'a str, uid: u32) -> Self {
        Self {
            path,
            uid,
            watchdog: Duration64::ZERO,
            restart: RestartPolicy::Never,
            requires: Conditions::NONE,
            provides: Conditions::NONE,
            readiness: ReadinessKind::Immediate,
            ready_within: tairix_init::DEFAULT_READY_WINDOW,
            after: "",
            enabled_by_default: true,
            class: "",
        }
    }

    /// The names of the services it is started after.
    pub fn after(&self) -> impl Iterator<Item = &'a str> {
        self.after.split(',').filter(|name| !name.is_empty())
    }
}

/// A set of named readiness conditions, as a `requires=` or `provides=`
/// option spells it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Conditions(u32);

const _: () = assert!(ReadyCondition::ALL.len() <= u32::BITS as usize);

impl Conditions {
    /// No condition.
    pub const NONE: Self = Self(0);

    /// Parse a comma-separated list of canonical condition names, refusing
    /// an unknown or empty name and a repeated one.
    fn parse(list: &str) -> Result<Self, ConfigError> {
        let mut set = Self::NONE;
        for name in list.split(',') {
            let condition = ReadyCondition::from_name(name).ok_or(ConfigError::UnknownOption)?;
            let bit = Self::bit(condition);
            if set.0 & bit != 0 {
                return Err(ConfigError::RepeatedOption);
            }
            set.0 |= bit;
        }
        Ok(set)
    }

    const fn bit(condition: ReadyCondition) -> u32 {
        1 << condition.as_u16()
    }

    /// Whether the set names no condition.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The conditions in the set, in wire-discriminant order.
    pub fn iter(self) -> impl Iterator<Item = ReadyCondition> {
        ReadyCondition::ALL
            .into_iter()
            .filter(move |&condition| self.0 & Self::bit(condition) != 0)
    }
}

/// A parsed, validated startup configuration borrowing from its source text.
///
/// Construct one with [`StartupConfig::parse`]. The borrow keeps the parser
/// allocation-free: the [`session`](Self::session) path and every
/// [`services`](Self::services) path point into the config text the caller
/// supplied and are valid for as long as that text lives.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StartupConfig<'a> {
    session: Launch<'a>,
    /// The declared `service` entries in declaration (launch) order; only
    /// the first [`service_count`](Self::service_count) entries are
    /// populated.
    services: [Launch<'a>; MAX_SERVICES],
    /// How many of [`services`](Self::services) are populated.
    service_count: usize,
    /// The declared `enrolled` entries in declaration order; only the first
    /// [`enrolled_count`](Self::enrolled_count) entries are populated.
    enrolled: [Launch<'a>; MAX_ENROLLED_SERVICES],
    /// How many of [`enrolled`](Self::enrolled) are populated.
    enrolled_count: usize,
    /// The declared `ondemand` entries in declaration order; only the first
    /// [`ondemand_count`](Self::ondemand_count) entries are populated.
    ondemand: [Launch<'a>; MAX_ONDEMAND_SERVICES],
    /// How many of [`ondemand`](Self::ondemand) are populated.
    ondemand_count: usize,
}

impl<'a> StartupConfig<'a> {
    /// Parse and validate a startup config `text`.
    ///
    /// # Errors
    ///
    /// Returns the matching [`ConfigError`] if `text` exceeds
    /// [`MAX_CONFIG_LEN`], contains an unknown or duplicated directive, gives a
    /// directive the wrong arguments, carries a non-absolute `session` /
    /// `service` path, omits or fails to resolve an account name, declares
    /// more than [`MAX_SERVICES`] services, or omits a required directive.
    /// The parser fails closed: a config it cannot fully understand — or
    /// whose identities it cannot fully resolve — yields no
    /// [`StartupConfig`].
    pub fn parse(text: &'a str) -> Result<Self, ConfigError> {
        const EMPTY: Launch<'_> = Launch::plain("", 0);
        if text.len() > MAX_CONFIG_LEN {
            return Err(ConfigError::TooLong);
        }

        let mut console = false;
        let mut session: Option<Launch<'a>> = None;
        let mut services: [Launch<'a>; MAX_SERVICES] = [EMPTY; MAX_SERVICES];
        let mut service_count = 0usize;
        let mut enrolled: [Launch<'a>; MAX_ENROLLED_SERVICES] = [EMPTY; MAX_ENROLLED_SERVICES];
        let mut enrolled_count = 0usize;
        let mut ondemand: [Launch<'a>; MAX_ONDEMAND_SERVICES] = [EMPTY; MAX_ONDEMAND_SERVICES];
        let mut ondemand_count = 0usize;

        for raw in text.lines() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }

            let mut fields = line.splitn(2, char::is_whitespace);
            let keyword = fields.next().unwrap_or_default();
            let argument = fields.next().map(str::trim).filter(|a| !a.is_empty());

            match keyword {
                "console" => {
                    if argument.is_some() {
                        return Err(ConfigError::UnexpectedArgument);
                    }
                    if console {
                        return Err(ConfigError::DuplicateDirective);
                    }
                    console = true;
                }
                "session" => {
                    let launch = parse_session(argument.ok_or(ConfigError::MissingArgument)?)?;
                    if session.is_some() {
                        return Err(ConfigError::DuplicateDirective);
                    }
                    session = Some(launch);
                }
                "service" => {
                    let launch = parse_launch(
                        argument.ok_or(ConfigError::MissingArgument)?,
                        Directive::Service,
                    )?;
                    ordered_after_declared(&launch, &services[..service_count], &[])?;
                    // `service` is repeatable; overflow fails closed rather
                    // than overrunning the fixed array.
                    if service_count >= MAX_SERVICES {
                        return Err(ConfigError::TooManyServices);
                    }
                    services[service_count] = launch;
                    service_count += 1;
                }
                "enrolled" => {
                    let launch = parse_launch(
                        argument.ok_or(ConfigError::MissingArgument)?,
                        Directive::Enrolled,
                    )?;
                    ordered_after_declared(
                        &launch,
                        &services[..service_count],
                        &enrolled[..enrolled_count],
                    )?;
                    if enrolled_count >= MAX_ENROLLED_SERVICES {
                        return Err(ConfigError::TooManyServices);
                    }
                    enrolled[enrolled_count] = launch;
                    enrolled_count += 1;
                }
                "ondemand" => {
                    let launch = parse_launch(
                        argument.ok_or(ConfigError::MissingArgument)?,
                        Directive::OnDemand,
                    )?;
                    if ondemand_count >= MAX_ONDEMAND_SERVICES {
                        return Err(ConfigError::TooManyServices);
                    }
                    ondemand[ondemand_count] = launch;
                    ondemand_count += 1;
                }
                _ => return Err(ConfigError::UnknownDirective),
            }
        }

        if !console {
            return Err(ConfigError::ConsoleRequired);
        }
        let session = session.ok_or(ConfigError::SessionRequired)?;
        Ok(Self {
            session,
            services,
            service_count,
            enrolled,
            enrolled_count,
            ondemand,
            ondemand_count,
        })
    }

    /// The user-session launch entry: the program path and the resolved
    /// uid of the account it runs as.
    #[must_use]
    pub fn session(&self) -> Launch<'a> {
        self.session
    }

    /// The long-running services `init` launches once at startup and
    /// supervises, in declaration (launch) order — each entry the program
    /// path plus its resolved account uid. Empty when the config declares
    /// none.
    #[must_use]
    pub fn services(&self) -> &[Launch<'a>] {
        &self.services[..self.service_count]
    }

    /// The enrolment-governed services, in declaration order. Each is
    /// registered only if the effective enrolment enables it, so an
    /// administrator's `disable` survives a reboot. Empty when the config
    /// declares none.
    #[must_use]
    pub fn enrolled(&self) -> &[Launch<'a>] {
        &self.enrolled[..self.enrolled_count]
    }

    /// The image's own enrolment layer: the name of every enrolled service
    /// its line does not ship off.
    pub fn enabled_by_image(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.enrolled()
            .iter()
            .filter(|entry| entry.enabled_by_default)
            .map(|entry| service_name(entry.path))
    }

    /// The on-demand services, in declaration order. Each is registered so a
    /// client can ask for it, and started only when one does. Empty when the
    /// config declares none.
    #[must_use]
    pub fn ondemand(&self) -> &[Launch<'a>] {
        &self.ondemand[..self.ondemand_count]
    }
}

/// Derive a service's short name from its bundle `Run` path.
///
/// A boot-floor service is named by its `.app` bundle directory:
/// `/System/Services/devmgr.app/Run` yields `devmgr`. That name is what the
/// service-manager engine uses to express dependencies and to label audit
/// records, so it must be stable and unique across the floor — which bundle
/// names are, since two bundles cannot share a directory.
///
/// The first path component ending in `.app` names the bundle; the text
/// before `.app` is the service name. A path with no non-empty `.app`
/// component falls back to the whole path, so a mis-shaped entry is still
/// named (and still unique, since paths are unique) rather than silently
/// empty — fail loud, never fabricate.
#[must_use]
pub fn service_name(path: &str) -> &str {
    for component in path.split('/') {
        if let Some(stem) = component.strip_suffix(tairix_abi::BUNDLE_SUFFIX) {
            if !stem.is_empty() {
                return stem;
            }
        }
    }
    path
}

/// Parse the `<path> <account>` a launch argument opens with: the path must
/// be absolute and the account must resolve against the compiled-in system
/// identity. What follows the account is left in `fields`.
fn parse_target<'a>(fields: &mut SplitWhitespace<'a>) -> Result<(&'a str, u32), ConfigError> {
    let path = fields.next().ok_or(ConfigError::MissingArgument)?;
    let account = fields.next().ok_or(ConfigError::MissingAccount)?;
    if !path.starts_with('/') {
        return Err(ConfigError::NotAbsolutePath);
    }
    let uid = tairix_users::system_account_uid(account).ok_or(ConfigError::UnknownAccount)?;
    Ok((path, uid.0))
}

/// Parse a `session` argument, which is only its target: the session
/// supervisor honours none of the unit options.
fn parse_session(argument: &str) -> Result<Launch<'_>, ConfigError> {
    let mut fields = argument.split_whitespace();
    let (path, uid) = parse_target(&mut fields)?;
    if fields.next().is_some() {
        return Err(ConfigError::UnknownOption);
    }
    Ok(Launch::plain(path, uid))
}

/// Refuse `launch` if it is ordered after a service none of the directives
/// declared before it — `floor` and `enrolled` — names, or after one that
/// waits on a condition, which may never hold and would hold it too.
fn ordered_after_declared(
    launch: &Launch<'_>,
    floor: &[Launch<'_>],
    enrolled: &[Launch<'_>],
) -> Result<(), ConfigError> {
    for name in launch.after() {
        let before = floor
            .iter()
            .chain(enrolled)
            .find(|before| service_name(before.path) == name)
            .ok_or(ConfigError::UndeclaredOrder)?;
        if !before.requires.is_empty() {
            return Err(ConfigError::ConflictingOptions);
        }
    }
    Ok(())
}

/// Validate an `after=` option's value: one or more names, none empty and
/// none repeated.
fn parse_after(list: &str) -> Result<&str, ConfigError> {
    let mut names = list.split(',');
    if names.clone().any(str::is_empty) {
        return Err(ConfigError::UnknownOption);
    }
    while let Some(name) = names.next() {
        if names.clone().any(|other| other == name) {
            return Err(ConfigError::RepeatedOption);
        }
    }
    Ok(list)
}

/// Which directive a launch line is.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Directive {
    /// A boot-floor `service`.
    Service,
    /// An `enrolled` service, which the enrolment record governs.
    Enrolled,
    /// An `ondemand` service, which must announce its own readiness whatever
    /// its options say.
    OnDemand,
}

/// Parse a `directive`'s argument — `<path> <account> [<key>=<value>…]` —
/// into a validated [`Launch`], each option at most once.
fn parse_launch(argument: &str, directive: Directive) -> Result<Launch<'_>, ConfigError> {
    let announced = directive == Directive::OnDemand;
    let mut fields = argument.split_whitespace();
    let (path, uid) = parse_target(&mut fields)?;
    let mut watchdog = None;
    let mut restart = None;
    let mut requires = None;
    let mut provides = None;
    let mut ready = None;
    let mut ready_within = None;
    let mut after = None;
    let mut off_by_default = None;
    let mut class = None;
    for option in fields {
        let (key, value) = option.split_once('=').ok_or(ConfigError::UnknownOption)?;
        let repeated = match key {
            "watchdog" => watchdog.replace(parse_seconds(value)?).is_some(),
            "ready_within" => ready_within.replace(parse_seconds(value)?).is_some(),
            "restart" => restart
                .replace(RestartPolicy::from_name(value).ok_or(ConfigError::UnknownOption)?)
                .is_some(),
            "requires" => requires.replace(Conditions::parse(value)?).is_some(),
            "provides" => provides.replace(Conditions::parse(value)?).is_some(),
            "ready" => ready
                .replace(ReadinessKind::from_name(value).ok_or(ConfigError::UnknownOption)?)
                .is_some(),
            "after" => after.replace(parse_after(value)?).is_some(),
            "default" if value == "off" => off_by_default.replace(()).is_some(),
            "class" if tairix_enrolment::validate_service_name(value).is_ok() => {
                class.replace(value).is_some()
            }
            _ => return Err(ConfigError::UnknownOption),
        };
        if repeated {
            return Err(ConfigError::RepeatedOption);
        }
    }
    let plain = Launch::plain(path, uid);
    if announced && after.is_some() {
        return Err(ConfigError::ConflictingOptions);
    }
    // Only the enrolment record can turn a service on, so only an enrolled
    // one can ship off.
    if off_by_default.is_some() && directive != Directive::Enrolled {
        return Err(ConfigError::ConflictingOptions);
    }
    let provides = provides.unwrap_or(plain.provides);
    let must_announce = announced || !provides.is_empty();
    let readiness = match ready {
        Some(ReadinessKind::Immediate) if must_announce => {
            return Err(ConfigError::ConflictingOptions)
        }
        Some(kind) => kind,
        None if must_announce => ReadinessKind::Notify,
        None => plain.readiness,
    };
    if ready_within.is_some() && readiness != ReadinessKind::Notify {
        return Err(ConfigError::ConflictingOptions);
    }
    Ok(Launch {
        watchdog: watchdog.unwrap_or(plain.watchdog),
        restart: restart.unwrap_or(plain.restart),
        requires: requires.unwrap_or(plain.requires),
        provides,
        readiness,
        ready_within: ready_within.unwrap_or(plain.ready_within),
        after: after.unwrap_or(plain.after),
        enabled_by_default: off_by_default.is_none(),
        class: class.unwrap_or(plain.class),
        ..plain
    })
}

/// Parse an interval option's value — `<n>s` — the one grammar `watchdog=`
/// and `ready_within=` share.
///
/// The `s` suffix is required and the count is whole seconds: a bare number
/// would leave the unit to the reader, and an interval misread by a factor of
/// a thousand either kills every healthy service or watches none of them.
/// Zero is refused rather than silently meaning "none", because a directive
/// that bothers to spell the option meant to ask for one.
fn parse_seconds(value: &str) -> Result<Duration64, ConfigError> {
    let digits = value
        .strip_suffix('s')
        .ok_or(ConfigError::MalformedInterval)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::MalformedInterval);
    }
    let secs: i64 = digits.parse().map_err(|_| ConfigError::MalformedInterval)?;
    if secs == 0 {
        return Err(ConfigError::MalformedInterval);
    }
    Ok(Duration64::from_secs(secs))
}

/// Count the `service` directives a startup config `text` declares.
///
/// This mirrors [`StartupConfig::parse`]'s tokenisation — each line has any
/// `#`-comment stripped, its surrounding whitespace trimmed, and its first
/// whitespace-delimited token taken as the keyword — closely enough for the
/// ASCII [`DEFAULT_CONFIG`] it is used on. It runs in `const` context so
/// [`MAX_SERVICES`] is the boot floor's own size rather than a hand-picked
/// number; a unit test asserts it agrees with the real parser on
/// [`DEFAULT_CONFIG`], so the two tokenisers can never silently drift for the
/// floor.
const fn count_keyword_directives(text: &str, keyword: &[u8]) -> usize {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut count = 0;
    let mut line_start = 0;
    let mut i = 0;
    while i <= len {
        if i == len || bytes[i] == b'\n' {
            if line_keyword_is(bytes, line_start, i, keyword) {
                count += 1;
            }
            line_start = i + 1;
        }
        i += 1;
    }
    count
}

/// Whether the config line `bytes[start..end]` opens with `keyword`: its
/// first whitespace-delimited token, after a `#`-comment is stripped and
/// surrounding whitespace trimmed, equals it exactly.
const fn line_keyword_is(bytes: &[u8], start: usize, end: usize, keyword: &[u8]) -> bool {
    let mut lo = start;
    let mut hi = end;
    // Strip an inline or whole-line comment beginning at the first `#`.
    let mut j = lo;
    while j < hi {
        if bytes[j] == b'#' {
            hi = j;
            break;
        }
        j += 1;
    }
    // Trim surrounding ASCII whitespace.
    while lo < hi && is_ascii_whitespace(bytes[lo]) {
        lo += 1;
    }
    while hi > lo && is_ascii_whitespace(bytes[hi - 1]) {
        hi -= 1;
    }
    // The keyword runs to the first whitespace (or the line's end).
    let mut keyword_end = lo;
    while keyword_end < hi && !is_ascii_whitespace(bytes[keyword_end]) {
        keyword_end += 1;
    }
    if keyword_end - lo != keyword.len() {
        return false;
    }
    let mut k = 0;
    while k < keyword.len() {
        if bytes[lo + k] != keyword[k] {
            return false;
        }
        k += 1;
    }
    true
}

/// The ASCII bytes `char::is_whitespace` matches, for the `const` floor-sizing
/// tokeniser (which cannot call the `str` methods the runtime parser uses).
const fn is_ascii_whitespace(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ')
}

#[cfg(test)]
mod tests {
    use super::{
        service_name, Conditions, ConfigError, Duration64, Launch, ReadinessKind, ReadyCondition,
        RestartPolicy, StartupConfig, DEFAULT_CONFIG, MAX_CONFIG_LEN, MAX_ENROLLED_SERVICES,
        MAX_ONDEMAND_SERVICES, MAX_SERVICES,
    };

    extern crate alloc;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write as _;

    /// The `requires=`/`provides=` set naming `network-up` alone.
    fn network_up() -> Conditions {
        Conditions::parse("network-up").expect("a canonical name")
    }

    #[test]
    fn default_config_parses_to_console_login_session_and_the_startup_services() {
        let config = StartupConfig::parse(DEFAULT_CONFIG).expect("default config parses");
        // Every service is a `<name>.app` bundle in the service store (a
        // service is an app), so the config names each bundle's `Run`
        // binary — and each entry's account resolves to the compiled-in
        // service uid it runs as (`plans/USERS.md`).
        assert_eq!(
            config.session(),
            Launch::plain("/System/Services/login.app/Run", tairix_users::LOGIN_UID.0)
        );
        // `sysinfod` announces readiness once its endpoint is bound, and the
        // services that query it as they start are ordered after it;
        // `netstack` is launched before `devmgr` so it is ready when `devmgr`
        // binds discovered NIC device channels to it, and `audiod` before
        // `devmgr` for the same reason with sound devices. `confd` needs
        // nothing from the others and nothing needs it before an application
        // runs.
        // `timed` is not here: it is the enrolment-governed tier, asserted
        // in its own test.
        assert_eq!(
            config.services(),
            &[
                Launch {
                    restart: RestartPolicy::OnFailure,
                    readiness: ReadinessKind::Notify,
                    ..Launch::plain(
                        "/System/Services/sysinfod.app/Run",
                        tairix_users::SYSINFOD_UID.0,
                    )
                },
                // The floor's one watchdog holder, so its options are part
                // of what the default config is asserted to mean.
                Launch {
                    watchdog: Duration64::from_secs(30),
                    restart: RestartPolicy::OnFailure,
                    provides: network_up(),
                    readiness: ReadinessKind::Notify,
                    ..Launch::plain(
                        "/System/Services/netstack.app/Run",
                        tairix_users::NETSTACK_UID.0,
                    )
                },
                Launch::plain(
                    "/System/Services/audiod.app/Run",
                    tairix_users::AUDIOD_UID.0
                ),
                Launch {
                    restart: RestartPolicy::OnFailure,
                    readiness: ReadinessKind::Notify,
                    after: "sysinfod",
                    ..Launch::plain(
                        "/System/Services/soundd.app/Run",
                        tairix_users::SOUNDD_UID.0,
                    )
                },
                Launch {
                    restart: RestartPolicy::OnFailure,
                    readiness: ReadinessKind::Notify,
                    after: "sysinfod",
                    ..Launch::plain(
                        "/System/Services/devmgr.app/Run",
                        tairix_users::DEVMGR_UID.0,
                    )
                },
                Launch::plain(
                    "/System/Services/seatmgr.app/Run",
                    tairix_users::SEATMGR_UID.0
                ),
                Launch::plain("/System/Services/confd.app/Run", tairix_users::CONFD_UID.0),
                Launch {
                    restart: RestartPolicy::OnFailure,
                    readiness: ReadinessKind::Notify,
                    ..Launch::plain(
                        "/System/Services/settingsd.app/Run",
                        tairix_users::SETTINGSD_UID.0,
                    )
                },
            ],
        );
    }

    #[test]
    fn default_config_enrols_the_governed_tier_and_starts_fontd_on_demand() {
        let config = StartupConfig::parse(DEFAULT_CONFIG).expect("default config parses");
        // The enrolment-governed tier, so a user who turns automatic
        // time-setting, link-local discovery or the fan's control off keeps
        // it off across a reboot.
        assert_eq!(
            config.enrolled(),
            &[
                Launch {
                    restart: RestartPolicy::OnFailure,
                    after: "sysinfod",
                    ..Launch::plain("/System/Services/timed.app/Run", tairix_users::TIMED_UID.0)
                },
                Launch {
                    restart: RestartPolicy::OnFailure,
                    requires: network_up(),
                    ..Launch::plain(
                        "/System/Services/discoveryd.app/Run",
                        tairix_users::DISCOVERYD_UID.0,
                    )
                },
                Launch {
                    restart: RestartPolicy::OnFailure,
                    after: "sysinfod",
                    ..Launch::plain(
                        "/System/Services/thermald.app/Run",
                        tairix_users::THERMALD_UID.0,
                    )
                },
                Launch {
                    restart: RestartPolicy::OnFailure,
                    after: "sysinfod",
                    ..Launch::plain("/System/Services/smbfs.app/Run", tairix_users::SMBFS_UID.0)
                },
                Launch {
                    restart: RestartPolicy::OnFailure,
                    requires: network_up(),
                    enabled_by_default: false,
                    class: "sharing",
                    ..Launch::plain("/System/Services/smbd.app/Run", tairix_users::SMBD_UID.0)
                },
                Launch {
                    watchdog: Duration64::from_secs(30),
                    restart: RestartPolicy::OnFailure,
                    readiness: ReadinessKind::Notify,
                    ..Launch::plain("/System/Services/wland.app/Run", tairix_users::WLAND_UID.0)
                },
            ],
        );
        // The on-demand tier: `fontd` alone. It is on neither list above,
        // which is the whole point — nothing starts it at boot, so a
        // headless machine never runs it at all.
        assert_eq!(
            config.ondemand(),
            &[Launch {
                readiness: ReadinessKind::Notify,
                ..Launch::plain("/System/Services/fontd.app/Run", tairix_users::FONTD_UID.0)
            }],
        );
        for started in config.services().iter().chain(config.enrolled()) {
            assert_ne!(started.path, "/System/Services/fontd.app/Run");
        }
        // The name the boot description registers is the name a font client
        // asks the manager to connect to; a drift here would leave every
        // graphical consumer connecting to a service nothing answers to.
        assert_eq!(
            service_name(config.ondemand()[0].path),
            tairix_abi::font_ipc::FONT_SERVICE_NAME
        );
    }

    #[test]
    fn service_name_is_the_bundle_stem_and_falls_back_to_the_whole_path() {
        // The `.app` bundle directory names the service.
        assert_eq!(service_name("/System/Services/devmgr.app/Run"), "devmgr");
        assert_eq!(
            service_name("/System/Services/sysinfod.app/Run"),
            "sysinfod"
        );
        // No `.app` component: fall back to the whole (unique) path rather
        // than an empty name.
        assert_eq!(
            service_name("/System/Services/netd"),
            "/System/Services/netd"
        );
        // A degenerate `.app` (empty stem) does not win the match; the whole
        // path is used.
        assert_eq!(service_name("/weird/.app/Run"), "/weird/.app/Run");
    }

    #[test]
    fn a_config_without_a_service_directive_has_no_services() {
        let config =
            StartupConfig::parse("console\nsession /System/Applications/Shell.app/Run login\n")
                .unwrap();
        assert!(config.services().is_empty());
    }

    #[test]
    fn service_directives_are_collected_in_declaration_order() {
        let config = StartupConfig::parse(
            "console\nservice /System/Services/devmgr.app/Run devmgr\nservice /System/Services/netd sysinfod\nsession /x login\n",
        )
        .expect("config parses");
        assert_eq!(
            config.services(),
            &[
                Launch::plain(
                    "/System/Services/devmgr.app/Run",
                    tairix_users::DEVMGR_UID.0
                ),
                Launch::plain("/System/Services/netd", tairix_users::SYSINFOD_UID.0),
            ],
        );
    }

    #[test]
    fn a_service_path_must_be_absolute() {
        assert_eq!(
            StartupConfig::parse("console\nservice devmgr devmgr\nsession /x login\n"),
            Err(ConfigError::NotAbsolutePath),
        );
        assert_eq!(
            StartupConfig::parse("console\nservice\nsession /x login\n"),
            Err(ConfigError::MissingArgument),
        );
    }

    #[test]
    fn a_directive_without_an_account_fails_closed() {
        assert_eq!(
            StartupConfig::parse("console\nsession /x\n"),
            Err(ConfigError::MissingAccount),
        );
        assert_eq!(
            StartupConfig::parse(
                "console\nservice /System/Services/devmgr.app/Run\nsession /x login\n"
            ),
            Err(ConfigError::MissingAccount),
        );
    }

    #[test]
    fn an_unknown_account_fails_closed() {
        // Neither an arbitrary name nor a *human* account resolves: only
        // the compiled-in system identity can run a boot service.
        assert_eq!(
            StartupConfig::parse("console\nsession /x nobody\n"),
            Err(ConfigError::UnknownAccount),
        );
        assert_eq!(
            StartupConfig::parse("console\nservice /svc root\nsession /x login\n"),
            Err(ConfigError::UnknownAccount),
        );
    }

    #[test]
    fn trailing_fields_after_the_account_fail_closed() {
        // Anything after the account must be a `key=value` option the
        // parser defines; a bare word is refused rather than ignored.
        assert_eq!(
            StartupConfig::parse("console\nsession /x login extra\n"),
            Err(ConfigError::UnknownOption),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession /x login nosuch=1\n"),
            Err(ConfigError::UnknownOption),
        );
        // A directive that takes no argument at all still refuses one.
        assert_eq!(
            StartupConfig::parse("console yes\nsession /x login\n"),
            Err(ConfigError::UnexpectedArgument),
        );
    }

    #[test]
    fn directive_options_parse_and_fail_closed() {
        let text = "console\n\
                    service /a.app/Run netstack watchdog=30s restart=on-failure\n\
                    session /x login\n";
        let config = StartupConfig::parse(text).expect("options parse");
        assert_eq!(
            config.services(),
            &[Launch {
                watchdog: Duration64::from_secs(30),
                restart: RestartPolicy::OnFailure,
                ..Launch::plain("/a.app/Run", tairix_users::NETSTACK_UID.0)
            }],
        );

        // Order is free — they are named options, not positions.
        let swapped = "console\n\
                       service /a.app/Run netstack restart=always watchdog=1s\n\
                       session /x login\n";
        let config = StartupConfig::parse(swapped).expect("options parse in any order");
        assert_eq!(config.services()[0].restart, RestartPolicy::Always);
        assert_eq!(config.services()[0].watchdog, Duration64::from_secs(1));

        // Every malformed liveness interval refuses the whole config. A
        // watchdog silently read as "none" would disable a defence without
        // saying so, which is exactly what must not happen.
        for bad in [
            "watchdog=30",   // no unit
            "watchdog=30ms", // not whole seconds
            "watchdog=s",    // no count
            "watchdog=0s",   // a directive that asks for one means it
            "watchdog=-5s",  // not a count at all
            "watchdog=",
        ] {
            let text =
                alloc::format!("console\nservice /a.app/Run netstack {bad}\nsession /x login\n");
            assert_eq!(
                StartupConfig::parse(&text),
                Err(ConfigError::MalformedInterval),
                "{bad}"
            );
        }
        // An unknown restart policy is refused rather than defaulted.
        assert_eq!(
            StartupConfig::parse(
                "console\nservice /a.app/Run netstack restart=on_failure\nsession /x login\n"
            ),
            Err(ConfigError::UnknownOption),
        );
    }

    /// Only the enrolment record turns a service on, so only an enrolled
    /// service ships off; anything else is a contradiction refused whole.
    #[test]
    fn an_enrolled_service_alone_ships_off() {
        let text = "console\n\
                    enrolled /System/Services/thermald.app/Run thermald default=off\n\
                    enrolled /System/Services/timed.app/Run timed\n\
                    session /x login\n";
        let config = StartupConfig::parse(text).expect("parses");
        assert!(!config.enrolled()[0].enabled_by_default);
        assert!(config.enrolled()[1].enabled_by_default, "on unless it says");
        assert!(config.enabled_by_image().eq(["timed"]), "the image's layer");
        for (line, refusal) in [
            (
                "service /a.app/Run netstack default=off",
                ConfigError::ConflictingOptions,
            ),
            (
                "ondemand /a.app/Run fontd default=off",
                ConfigError::ConflictingOptions,
            ),
            (
                "enrolled /a.app/Run timed default=on",
                ConfigError::UnknownOption,
            ),
            (
                "enrolled /a.app/Run timed default=",
                ConfigError::UnknownOption,
            ),
            (
                "enrolled /a.app/Run timed default=off default=off",
                ConfigError::RepeatedOption,
            ),
        ] {
            let text = alloc::format!("console\n{line}\nsession /x login\n");
            assert_eq!(StartupConfig::parse(&text), Err(refusal), "{line}");
        }
    }

    /// A `notify` service may take longer than the default to come up when
    /// it says so; an `immediate` one has no window to lengthen.
    #[test]
    fn a_readiness_window_is_declared_for_a_notify_service_alone() {
        let text = "console\n\
                    service /a.app/Run devmgr ready=notify ready_within=300s\n\
                    session /x login\n";
        let config = StartupConfig::parse(text).expect("options parse");
        assert_eq!(
            config.services()[0].ready_within,
            Duration64::from_secs(300)
        );
        let defaulted = "console\nservice /a.app/Run devmgr ready=notify\nsession /x login\n";
        assert_eq!(
            StartupConfig::parse(defaulted).expect("parses").services()[0].ready_within,
            tairix_init::DEFAULT_READY_WINDOW
        );
        for (bad, refusal) in [
            ("ready_within=300s", ConfigError::ConflictingOptions),
            (
                "ready=notify ready_within=300",
                ConfigError::MalformedInterval,
            ),
            (
                "ready=notify ready_within=0s",
                ConfigError::MalformedInterval,
            ),
        ] {
            let text =
                alloc::format!("console\nservice /a.app/Run devmgr {bad}\nsession /x login\n");
            assert_eq!(StartupConfig::parse(&text), Err(refusal), "{bad}");
        }
    }

    #[test]
    fn condition_options_parse_into_sets_and_make_a_provider_notify_ready() {
        let text = "console\n\
                    service /a.app/Run netstack provides=network-up\n\
                    service /b.app/Run discoveryd requires=seat-available,network-up\n\
                    service /c.app/Run sysinfod\n\
                    session /x login\n";
        let config = StartupConfig::parse(text).expect("condition options parse");
        let [provider, requirer, plain] = config.services() else {
            panic!("three services");
        };
        assert_eq!(provider.provides, network_up());
        assert!(provider.requires.is_empty());
        assert_eq!(provider.readiness, ReadinessKind::Notify);
        assert_eq!(
            requirer.requires.iter().collect::<Vec<_>>(),
            [ReadyCondition::NetworkUp, ReadyCondition::SeatAvailable],
        );
        assert_eq!(requirer.readiness, ReadinessKind::Immediate);
        assert_eq!(plain.readiness, ReadinessKind::Immediate);
    }

    #[test]
    fn readiness_is_declared_or_implied_and_never_contradicted() {
        let parse = |directive: &str| {
            StartupConfig::parse(&alloc::format!("console\n{directive}\nsession /x login\n")).map(
                |config| {
                    config
                        .services()
                        .iter()
                        .chain(config.ondemand())
                        .map(|launch| launch.readiness)
                        .collect::<Vec<_>>()
                },
            )
        };
        for (directive, readiness) in [
            ("service /a.app/Run soundd", ReadinessKind::Immediate),
            (
                "service /a.app/Run soundd ready=immediate",
                ReadinessKind::Immediate,
            ),
            (
                "service /a.app/Run soundd ready=notify",
                ReadinessKind::Notify,
            ),
            (
                "service /a.app/Run netstack provides=network-up",
                ReadinessKind::Notify,
            ),
            (
                "service /a.app/Run netstack provides=network-up ready=notify",
                ReadinessKind::Notify,
            ),
            ("ondemand /a.app/Run fontd", ReadinessKind::Notify),
            (
                "ondemand /a.app/Run fontd ready=notify",
                ReadinessKind::Notify,
            ),
        ] {
            assert_eq!(parse(directive), Ok(alloc::vec![readiness]), "{directive}");
        }
        for (directive, refusal) in [
            // What a provider provides cannot hold before it says so.
            (
                "service /a.app/Run netstack provides=network-up ready=immediate",
                ConfigError::ConflictingOptions,
            ),
            // A client connecting on demand waits for the endpoint, which
            // only the service knows it has bound.
            (
                "ondemand /a.app/Run fontd ready=immediate",
                ConfigError::ConflictingOptions,
            ),
            (
                "service /a.app/Run soundd ready=Notify",
                ConfigError::UnknownOption,
            ),
            (
                "service /a.app/Run soundd ready=",
                ConfigError::UnknownOption,
            ),
            (
                "service /a.app/Run soundd ready=notify ready=notify",
                ConfigError::RepeatedOption,
            ),
        ] {
            assert_eq!(parse(directive), Err(refusal), "{directive}");
        }
    }

    #[test]
    fn an_order_names_only_services_declared_before_it() {
        let text = "console\n\
                    service /sysinfod.app/Run sysinfod ready=notify\n\
                    service /soundd.app/Run soundd after=sysinfod\n\
                    enrolled /smbfs.app/Run smbfs after=sysinfod,soundd\n\
                    enrolled /timed.app/Run timed after=smbfs\n\
                    session /x login\n";
        let config = StartupConfig::parse(text).expect("orders parse");
        assert!(config.services()[0].after().next().is_none());
        assert!(config.services()[1].after().eq(["sysinfod"]));
        assert!(config.enrolled()[0].after().eq(["sysinfod", "soundd"]));
        assert!(config.enrolled()[1].after().eq(["smbfs"]));
        let floor = "service /sysinfod.app/Run sysinfod\n";
        for (directives, refusal) in [
            // Declared later, or never: refusing both keeps every order acyclic.
            (
                "service /soundd.app/Run soundd after=sysinfod\n\
                 service /sysinfod.app/Run sysinfod",
                ConfigError::UndeclaredOrder,
            ),
            (
                "service /soundd.app/Run soundd after=soundd",
                ConfigError::UndeclaredOrder,
            ),
            (
                "service /soundd.app/Run soundd after=sysinfo",
                ConfigError::UndeclaredOrder,
            ),
            // A service is named by its bundle, never by its account.
            (
                "service /a.app/Run sysinfod\nservice /soundd.app/Run soundd after=sysinfod",
                ConfigError::UndeclaredOrder,
            ),
            // A floor service is never ordered after one an administrator
            // may disable.
            (
                "enrolled /smbfs.app/Run smbfs\nservice /soundd.app/Run soundd after=smbfs",
                ConfigError::UndeclaredOrder,
            ),
        ] {
            let text = alloc::format!("console\n{directives}\nsession /x login\n");
            assert_eq!(StartupConfig::parse(&text), Err(refusal), "{directives}");
        }
        for (option, refusal) in [
            ("after=", ConfigError::UnknownOption),
            ("after=sysinfod,", ConfigError::UnknownOption),
            (",after=sysinfod", ConfigError::UnknownOption),
            ("after=sysinfod,sysinfod", ConfigError::RepeatedOption),
            ("after=sysinfod after=sysinfod", ConfigError::RepeatedOption),
        ] {
            let text = alloc::format!(
                "console\n{floor}service /soundd.app/Run soundd {option}\nsession /x login\n"
            );
            assert_eq!(StartupConfig::parse(&text), Err(refusal), "{option}");
        }
        for directives in [
            // A client's connect starts it, not the boot.
            "service /sysinfod.app/Run sysinfod\nondemand /fontd.app/Run fontd after=sysinfod",
            // What waits on a condition may never start, and would hold it.
            "service /discoveryd.app/Run discoveryd requires=network-up\n\
             enrolled /smbfs.app/Run smbfs after=discoveryd",
        ] {
            let text = alloc::format!("console\n{directives}\nsession /x login\n");
            assert_eq!(
                StartupConfig::parse(&text),
                Err(ConfigError::ConflictingOptions),
                "{directives}"
            );
        }
    }

    #[test]
    fn a_malformed_or_repeated_option_refuses_the_whole_config() {
        for (option, refusal) in [
            ("requires=network_up", ConfigError::UnknownOption),
            ("requires=", ConfigError::UnknownOption),
            ("requires=network-up,", ConfigError::UnknownOption),
            ("provides=,network-up", ConfigError::UnknownOption),
            (
                "requires=network-up,network-up",
                ConfigError::RepeatedOption,
            ),
            (
                "requires=network-up requires=seat-available",
                ConfigError::RepeatedOption,
            ),
            ("restart=never restart=always", ConfigError::RepeatedOption),
            ("watchdog=1s watchdog=1s", ConfigError::RepeatedOption),
        ] {
            let text =
                alloc::format!("console\nservice /a.app/Run netstack {option}\nsession /x login\n");
            assert_eq!(StartupConfig::parse(&text), Err(refusal), "{option}");
        }
    }

    #[test]
    fn a_session_carries_no_unit_option() {
        for option in [
            "restart=never",
            "watchdog=5s",
            "requires=network-up",
            "ready=notify",
        ] {
            let text = alloc::format!("console\nsession /x login {option}\n");
            assert_eq!(
                StartupConfig::parse(&text),
                Err(ConfigError::UnknownOption),
                "{option}"
            );
        }
    }

    #[test]
    fn max_services_is_the_boot_floor_service_count() {
        // The bound is derived from the floor itself, so the compiled-in
        // floor exactly fills it: the `const` tokeniser and the real parser
        // agree on how many `service` directives the floor declares, and the
        // floor is never truncated by a stale magic cap.
        let floor = StartupConfig::parse(DEFAULT_CONFIG).expect("the boot floor parses");
        assert_eq!(floor.services().len(), MAX_SERVICES);
        // The current floor is sysinfod, netstack, audiod, soundd, devmgr,
        // seatmgr, confd, settingsd; this pins the derived value so a change
        // to the floor is a conscious one.
        assert_eq!(MAX_SERVICES, 8);
        // The same derivation over the `enrolled` keyword: `timed`,
        // `discoveryd`, `thermald`, `smbfs`, `smbd` and `wland`.
        assert_eq!(floor.enrolled().len(), MAX_ENROLLED_SERVICES);
        assert_eq!(MAX_ENROLLED_SERVICES, 6);
        // And over `ondemand`: `fontd` alone.
        assert_eq!(floor.ondemand().len(), MAX_ONDEMAND_SERVICES);
        assert_eq!(MAX_ONDEMAND_SERVICES, 1);
    }

    #[test]
    fn ondemand_directives_are_collected_in_order_and_bounded() {
        let config = StartupConfig::parse(
            "console\n\
             session /x login\n\
             ondemand /System/Services/fontd.app/Run fontd\n",
        )
        .expect("an on-demand directive parses");
        assert_eq!(
            config.ondemand(),
            &[Launch {
                readiness: ReadinessKind::Notify,
                ..Launch::plain("/System/Services/fontd.app/Run", tairix_users::FONTD_UID.0)
            }],
        );
        // An on-demand entry is on no other list: registering it must not
        // also start it.
        assert!(config.services().is_empty());
        assert!(config.enrolled().is_empty());

        // The bound is derived from the floor the same way the others are,
        // and an overflow fails closed rather than dropping an entry.
        let mut text = String::from("console\nsession /x login\n");
        for n in 0..=MAX_ONDEMAND_SERVICES {
            let _ = writeln!(text, "ondemand /System/Services/o{n} fontd");
        }
        assert_eq!(
            StartupConfig::parse(&text),
            Err(ConfigError::TooManyServices),
        );
    }

    #[test]
    fn an_ondemand_directive_validates_like_every_other_launch() {
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nondemand\n"),
            Err(ConfigError::MissingArgument),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nondemand relative fontd\n"),
            Err(ConfigError::NotAbsolutePath),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nondemand /x\n"),
            Err(ConfigError::MissingAccount),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nondemand /x nobody-here\n"),
            Err(ConfigError::UnknownAccount),
        );
    }

    #[test]
    fn more_than_the_enrolled_bound_fails_closed() {
        // The enrolment-governed tier is bounded by its own derivation the
        // same way the floor is, and overflows fail closed rather than
        // dropping an entry.
        let mut text = String::from("console\nsession /x login\n");
        for n in 0..=MAX_ENROLLED_SERVICES {
            let _ = writeln!(text, "enrolled /System/Services/e{n} timed");
        }
        assert_eq!(
            StartupConfig::parse(&text),
            Err(ConfigError::TooManyServices),
        );
    }

    #[test]
    fn more_than_the_floor_bound_fails_closed() {
        // A config declaring more `service` directives than the floor sizes
        // for is refused outright rather than overrunning the array or
        // dropping entries (fail closed).
        let mut text = String::from("console\nsession /x login\n");
        for n in 0..=MAX_SERVICES {
            let _ = writeln!(text, "service /System/Services/s{n} devmgr");
        }
        assert_eq!(
            StartupConfig::parse(&text),
            Err(ConfigError::TooManyServices),
        );
    }

    #[test]
    fn exactly_the_floor_bound_is_accepted() {
        // A config filling the floor bound exactly parses; every declared
        // service is kept.
        let mut text = String::from("console\nsession /x login\n");
        for n in 0..MAX_SERVICES {
            let _ = writeln!(text, "service /System/Services/s{n} devmgr");
        }
        let config = StartupConfig::parse(&text).expect("exactly the bound parses");
        assert_eq!(config.services().len(), MAX_SERVICES);
    }

    #[test]
    fn comments_blank_lines_and_inline_comments_are_ignored() {
        let text = "\
# a leading comment
\t
console   # open it
session /System/Applications/Shell.app/Run login   # the login service
";
        let config = StartupConfig::parse(text).expect("config parses");
        assert_eq!(config.session().path, "/System/Applications/Shell.app/Run");
    }

    #[test]
    fn surrounding_whitespace_is_tolerated() {
        let config = StartupConfig::parse(
            "   console  \n   session    /System/Applications/Shell.app/Run  login \n",
        )
        .unwrap();
        assert_eq!(config.session().path, "/System/Applications/Shell.app/Run");
    }

    #[test]
    fn unknown_directive_fails_closed() {
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nlaunch /y\n"),
            Err(ConfigError::UnknownDirective),
        );
    }

    #[test]
    fn duplicate_directive_is_rejected() {
        assert_eq!(
            StartupConfig::parse("console\nconsole\nsession /x login\n"),
            Err(ConfigError::DuplicateDirective),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession /x login\nsession /y login\n"),
            Err(ConfigError::DuplicateDirective),
        );
    }

    #[test]
    fn console_rejects_an_argument() {
        assert_eq!(
            StartupConfig::parse("console now\nsession /x login\n"),
            Err(ConfigError::UnexpectedArgument),
        );
    }

    #[test]
    fn session_requires_an_absolute_path_argument() {
        assert_eq!(
            StartupConfig::parse("console\nsession\n"),
            Err(ConfigError::MissingArgument),
        );
        assert_eq!(
            StartupConfig::parse("console\nsession System/Commands/elsh.app/Run login\n"),
            Err(ConfigError::NotAbsolutePath),
        );
    }

    #[test]
    fn a_required_directive_must_be_present() {
        assert_eq!(
            StartupConfig::parse("session /System/Applications/Shell.app/Run login\n"),
            Err(ConfigError::ConsoleRequired),
        );
        assert_eq!(
            StartupConfig::parse("console\n"),
            Err(ConfigError::SessionRequired),
        );
        assert_eq!(StartupConfig::parse(""), Err(ConfigError::ConsoleRequired));
    }

    #[test]
    fn an_oversized_config_is_refused_before_scanning() {
        let mut text = String::from("console\nsession /System/Applications/Shell.app/Run login\n");
        while text.len() <= MAX_CONFIG_LEN {
            text.push_str("# padding comment line\n");
        }
        assert_eq!(StartupConfig::parse(&text), Err(ConfigError::TooLong));
    }

    #[test]
    fn config_error_display_is_stable() {
        assert_eq!(
            format!("{}", ConfigError::UnknownDirective),
            "startup config names an unknown directive",
        );
    }

    use super::{render_banner, BANNER_MAX};
    use tairix_abi::{Arch, BootFacts, CpuName};

    /// Render with the given facts into a fresh buffer.
    fn banner(facts: Option<BootFacts>) -> String {
        let mut buf = [0u8; BANNER_MAX];
        String::from(render_banner(facts, &mut buf))
    }

    /// A [`CpuName`] from a string the tests know is well formed.
    fn cpu_name(name: &str) -> CpuName {
        CpuName::new(name).expect("valid name")
    }

    #[test]
    fn banner_renders_only_the_cpu_name_and_cores() {
        // The kernel drew the identity + RAM line; `init` adds only the
        // processor line, on its own line beneath it.
        let facts = BootFacts {
            arch: Arch::X86_64,
            cpu_name: cpu_name("Intel(R) Xeon(R) CPU E5-2690 v4 @ 2.60GHz"),
            cpu_count: 36,
            memory_bytes: 8192 * 1024 * 1024,
        };
        assert_eq!(
            banner(Some(facts)),
            "\nIntel(R) Xeon(R) CPU E5-2690 v4 @ 2.60GHz, 36 cores\n",
        );
    }

    #[test]
    fn banner_does_not_repeat_the_ram_figure_the_kernel_showed() {
        let facts = BootFacts {
            arch: Arch::Aarch64,
            cpu_name: cpu_name("ARM Cortex-A72"),
            cpu_count: 4,
            memory_bytes: 8192 * 1024 * 1024,
        };
        let text = banner(Some(facts));
        assert!(!text.contains("MiB"), "{text}");
        assert!(!text.contains("GiB"), "{text}");
        assert!(!text.contains("TAIRiX"), "{text}");
        assert_eq!(text, "\nARM Cortex-A72, 4 cores\n");
    }

    #[test]
    fn banner_falls_back_to_unknown_processor_without_a_cpu_name() {
        let facts = BootFacts {
            arch: Arch::Riscv64,
            cpu_name: CpuName::UNKNOWN,
            cpu_count: 2,
            memory_bytes: 512 * 1024 * 1024,
        };
        assert_eq!(
            banner(Some(facts)),
            "\nUnknown riscv64 processor, 2 cores\n"
        );
    }

    #[test]
    fn banner_uses_the_singular_for_one_core() {
        let facts = BootFacts {
            arch: Arch::Aarch64,
            cpu_name: cpu_name("ARM Cortex-A53"),
            cpu_count: 1,
            memory_bytes: 128 * 1024 * 1024,
        };
        assert_eq!(banner(Some(facts)), "\nARM Cortex-A53, 1 core\n");
    }

    #[test]
    fn banner_without_facts_is_empty() {
        // The kernel already drew the identity line; with no machine facts
        // there is nothing for `init` to add — never a fabricated line.
        assert_eq!(banner(None), "");
    }

    #[test]
    fn banner_always_fits_its_buffer() {
        // The worst representable inputs — a maximum-length CPU name,
        // saturated counts — still fit BANNER_MAX, so the fail-closed
        // truncation refusal can never fire for real facts.
        let facts = BootFacts {
            arch: Arch::Riscv64,
            cpu_name: cpu_name(&"x".repeat(tairix_abi::CPU_NAME_LEN)),
            cpu_count: u32::MAX,
            memory_bytes: u64::MAX,
        };
        let text = banner(Some(facts));
        assert!(text.starts_with('\n'));
        assert!(text.ends_with(" cores\n"), "{text}");
        // The unknown-name fallback's worst case fits too.
        let facts = BootFacts {
            cpu_name: CpuName::UNKNOWN,
            ..facts
        };
        let text = banner(Some(facts));
        assert!(text.ends_with(" cores\n"), "{text}");
    }
}
