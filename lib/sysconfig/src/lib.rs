//! The boot-time system-configuration store engine.
//!
//! TAIRiX keeps its machine-wide boot-time configuration in one text
//! document, `system.conf`, in two layers ([`LAYERS`]): the image's own
//! default, read-only on the `/System` volume, and the administrator's at
//! [`CONFIG_PATH`](`/System/Settings/Configuration/system.conf`), which
//! replaces the default whole once it exists. This crate is the **single
//! definition** of that document: the line grammar, the closed key registry,
//! each key's typed value set, the fail-closed parser, and the canonical
//! render. The settings service writes the administrator's layer through this
//! engine and every consumer reads through it, so the writer and the readers
//! can never diverge.
//!
//! The administrator's layer is on the root volume, so a consumer that runs
//! before the root is mounted has only the image's, and one that can reach
//! neither runs on defaults ([`SystemConfig::default`]).
//!
//! # Grammar
//!
//! The text is a sequence of lines. A `#` begins a comment that runs to the
//! end of the line; blank and comment-only lines are ignored. Every other
//! line is one setting: a key from the closed registry, whitespace, and a
//! single value from that key's closed value set. Keys may appear at most
//! once. The registry today:
//!
//! * `os.loginType` — `text` or `graphical` (default): which session type
//!   the login service offers as the boot default (`plans/DISPLAY.md` D7d).
//!   The graphical default still degrades to the text prompt on a machine
//!   that cannot run one — no live display service, no desktop bundle, or
//!   no login-screen bundle — never an error.
//! * `os.hostname` — the machine's host name (RFC 1123), `tairix` by
//!   default: what the system identity reports, and, by its first label,
//!   what the machine is announced as and its file server answers to.
//! * `cache.all` — `on` (default) or `off`: the master caching switch. `off`
//!   is a ceiling that disables every SMARTRAM cache regardless of the
//!   per-class settings below.
//! * `cache.filesystem`, `cache.block`, `cache.transform`, `cache.semantic` —
//!   `auto` (default) or `off`: the per-class caching switches for the four
//!   live SMARTRAM caches (`plans/SMARTRAM.md`). `auto` lets the memory-
//!   pressure governor manage the class (today's behaviour); `off` hard-
//!   disables it (a real bypass — the cache admits and holds nothing). There
//!   is deliberately no per-class `on`: a class cannot be forced to ignore
//!   memory pressure without breaking the SMARTRAM reserve invariants. The
//!   effective mode of a class is `off` whenever `cache.all` is `off`, else
//!   the class's own value (see [`SystemConfig::effective_cache`]).
//! * `net.ipv4.enabled`, `net.ipv6.enabled` — `true` (default) or `false`:
//!   the stack-wide address-family switches (`plans/NETWORK.md` section 6.2).
//!   A disabled family binds no addresses, answers no packets, and refuses
//!   family-specific socket creation with a typed error — fail closed, not a
//!   silent drop.
//! * `net.ipv6.privacy` — `true` or `false` (default): whether the stack
//!   forms RFC 8981 temporary (privacy) IPv6 addresses in addition to the
//!   stable SLAAC address.
//! * `net.tcp.syncookies` — `auto` (default) or `always`: the SYN-flood
//!   defence policy. `auto` keeps a bounded half-open queue and falls back to
//!   stateless cookies on overflow; `always` answers every SYN statelessly.
//!   There is deliberately no `off`: an undefended SYN queue is a security
//!   regression, never a configuration.
//! * `net.tcp.keepalive` — `true` or `false` (default): whether TCP
//!   connections send RFC 9293 §3.8.4 keepalive probes on an idle link. When
//!   enabled, every connection is probed after the standard idle interval and
//!   torn down if the peer stops answering; `false` (RFC 1122 §4.2.3.6) never
//!   probes and never tears an idle connection down for inactivity.
//! * `net.tcp.ecn` — `true` or `false` (default): whether TCP connections
//!   negotiate RFC 3168 Explicit Congestion Notification. When enabled, a
//!   connection offers ECN in its SYN/SYN-ACK and, once negotiated, marks
//!   eligible segments ECT(0) and treats a CE mark as a congestion signal
//!   instead of forcing a drop; `false` leaves connections Not-ECT.
//! * `net.sockets.mem` — `auto` (default) or a byte size such as `64M`:
//!   the network stack's socket-memory budget, in *bytes* rather than a
//!   count of sockets, because bytes are what a socket actually costs. The
//!   same budget therefore carries a great many idle sockets or far fewer
//!   fully-buffered connections, according to the workload, instead of the
//!   stack provisioning for one and refusing the other. `auto` sizes it
//!   from the machine's usable physical RAM; a size is the administrator
//!   overriding that. Each principal may hold a sixteenth, so the stack
//!   always has room for sixteen. There is deliberately no `unlimited`:
//!   the budget bounds the stack's own heap, and a bound that can be
//!   switched off is not one.
//! * `wireless.control` — `seat` (default) or `admin`: who besides an
//!   administrator may change the machine's Wi-Fi. `seat` lets whoever is at
//!   the machine join and leave networks; `admin` leaves them reading only
//!   (`plans/WIRELESS.md` §0).
//! * `wireless.country` — `world` (default) or an ISO 3166 alpha-2 code
//!   such as `GB`: the regulatory rules every radio applies.
//! * `wireless.private-address` — `on` (default) or `off`: whether a
//!   network new to the machine is joined from an address of its own rather
//!   than the radio's.
//! * `smb.dialect.floor` — `3.0` (default), `3.0.2` or `3.1.1`: the oldest
//!   SMB dialect the network-share service settles on for any connection,
//!   above whatever floor a request names (`plans/SMB.md`). A server that
//!   speaks nothing as new is not reached; a connection made again after a
//!   drop is held to the floor in force then. Every connection is encrypted
//!   whatever is chosen, and there is no value below `3.0`.
//! * `time.servers` — `none` (default) or a comma-separated list of at most
//!   [`MAX_TIME_SERVERS`] network time servers, each a host name or an
//!   address literal (`plans/TIMESYNC.md` §3). This key is the *operator's*
//!   choice and outranks every other source; `none` means they expressed
//!   none, not that the machine never queries — the clock service then
//!   prefers what DHCP offered, and failing that its own built-in
//!   public-pool fallback.
//! * `time.refresh` — `6h`, `12h`, `1d` (default), `2d`, or `7d`: how much
//!   *uptime* passes between steady-state re-queries. A closed set rather
//!   than a free-form span, so no configuration can ask for a cadence that
//!   abuses a public server; the client's own hard floor applies on top.
//! * `time.network` — `on` (default) or `off`: whether the clock is kept from
//!   the network at all. Off, the clock service queries no server but still
//!   sets the clock from the board's clock chip at boot.
//! * `time.zone` — `default` or a zone's IANA name (`Europe/London`): the
//!   civil time zone the machine keeps, which a reader who has chosen none
//!   reads and the login screen shows. `default` is the zone store's own; a
//!   name only needs a zone name's shape here, and a reader passes over one
//!   its store does not hold.
//! * `input.mouse.debounce` — whole milliseconds, `25` by default, `0` to
//!   disable: how long after a pointing device reports a button released the
//!   *same* button's next press it reports is treated as switch chatter rather
//!   than a distinct click. A
//!   worn switch can emit a second press a few milliseconds after release that
//!   the device meant as one click, and the seat cannot ask the device which it
//!   meant. Bounded by [`MAX_CLICK_DEBOUNCE_MS`]. Set it to `0` for a device
//!   whose rapid-fire mode deliberately emits click pairs at ~10 ms: that is
//!   real user intent and must not be suppressed. Motion and scroll are never
//!   debounced.
//! * `audio.output`, `audio.input` — `auto` (default) or an endpoint's
//!   location (`<16 hex digits>.<index>`, as `audioctl` lists it): the sink
//!   and the source the machine prefers as defaults beneath any session's
//!   own choice, and the whole choice before login and on a headless
//!   machine. `auto` is the first device bound (`plans/SOUND.md`).
//! * `audio.level` — a level in decibels, `0dB` (default) or an attenuation
//!   such as `-12dB` or `-6.5dB`, to at most two decimals: what every sink
//!   and source starts at. Never above `0dB`: a level never raises a signal
//!   past its device's own 0 dB point.
//! * `cooling.fan.mode` — `off` (default), `on` or `auto`: whether the CPU
//!   fan on the board's header is left undriven, run always, or switched by
//!   the processor's temperature (`plans/COOLING.md`).
//! * `cooling.fan.line` — `none` (default), or the GPIO line the fan is wired
//!   to, from 0 to 63. A mode that runs the fan with no line is a fault the
//!   cooling service states.
//! * `cooling.fan.signal` — `active-high` (default) or `active-low`: which
//!   level of the line runs the fan.
//! * `cooling.fan.start` — whole degrees Celsius, `65` by default, from 40 to
//!   85: the temperature an automatic fan starts at.
//! * `cooling.fan.hysteresis` — whole degrees Celsius, `10` by default, from
//!   2 to 20: how far a running automatic fan cools the processor before it
//!   stops, so the stop is always below the start.
//!
//! # Security
//!
//! The store text is **untrusted input** to every consumer: the parser is
//! bounded ([`MAX_CONFIG_LEN`]), allocation-free, and fails closed
//! ([`ConfigError`]) on anything it does not fully understand — an unknown
//! key, a value outside the key's set, a duplicate, or an oversized
//! document. A boot-time consumer that cannot fully parse the store runs on
//! defaults rather than guessing at a partial intent; the write path
//! (`configure`) refuses the edit outright. The engine itself performs no
//! I/O and holds no authority: reading and writing the file go through the
//! secured VFS under the caller's own kernel-attested identity, so only a
//! principal the per-inode policy admits (the system administrator) can
//! change the store.

#![no_std]
#![deny(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::audio::{AudioBaseline, AudioGain, AudioLocation};
use tairix_abi::driver::gpio::{Polarity, GPIO_HEADER_LINES_MAX};
use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::net_ipc::{
    socket_budget_for_ram, NetworkSettings, SOCKET_BUDGET_MAX_SETTABLE, SOCKET_BUDGET_MIN_SETTABLE,
};
use tairix_abi::netshare_ipc::DialectFloor;
use tairix_abi::thermal_ipc::{FanMode, FanPolicy, FAN_HYSTERESIS_CELSIUS, FAN_START_CELSIUS};
use tairix_abi::time::Duration64;
use tairix_abi::zone::ZoneName;
use tairix_abi::MAX_TIME_SERVERS;
use tairix_util::conf::{setting_line, Located, ValueShape};

/// The administrator's layer of the document.
pub const CONFIG_PATH: &str = SystemConfigFile::System.path();

/// Where a reader takes the document from, first to last
/// ([`SystemConfigFile::layers`]).
pub const LAYERS: [&str; 2] = SystemConfigFile::System.layers();

// A settings change can name every key at once, and carry any document this
// engine accepts.
const _: () = {
    assert!(Key::ALL.len() <= tairix_abi::settings_ipc::MAX_SETTINGS);
    assert!(MAX_CONFIG_LEN <= tairix_abi::settings_ipc::DOCUMENT_MAX);
    let mut i = 0;
    while i < Key::ALL.len() {
        assert!(Key::ALL[i].name().len() <= tairix_abi::settings_ipc::NAME_MAX);
        i += 1;
    }
};

/// Default pointer-button chatter window in milliseconds
/// (`input.mouse.debounce`).
///
/// Comfortably above the few milliseconds a mechanical switch chatters for, and
/// comfortably below the 60–100 ms between presses of a deliberate human
/// double-click, so the default suppresses chatter without touching a real
/// second click.
pub const DEFAULT_CLICK_DEBOUNCE_MS: u16 = 25;

/// Largest pointer-button chatter window an operator may configure, in
/// milliseconds.
///
/// A validation bound on untrusted store text, not a capacity: a window this
/// side of a tenth of a second cannot swallow a deliberate click, while an
/// unbounded one could make the pointer appear dead.
pub const MAX_CLICK_DEBOUNCE_MS: u16 = 100;

/// Longest single `time.servers` entry, in bytes: the longest dotted DNS name
/// RFC 1035 §2.3.4 allows (255 wire bytes, so 253 in dotted form), which also
/// comfortably admits any address literal. A longer entry is refused rather
/// than truncated.
pub const MAX_TIME_SERVER_LEN: usize = 253;

/// The `time.servers` spelling for "the operator named none", so an empty list
/// still has a canonical value and the render/parse round trip stays exact.
pub const NO_TIME_SERVERS: &str = "none";

/// Maximum length, in bytes, of a store text [`SystemConfig::parse`] will
/// consider: the document's own bound, which the kernel's read answers. A
/// larger input is refused outright ([`ConfigError::TooLong`]) rather than
/// scanned.
pub const MAX_CONFIG_LEN: usize = SystemConfigFile::System.max_len();

/// Which session type the login service starts for an authenticated user
/// (`os.loginType`). System policy, never a per-login prompt.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum LoginType {
    /// The text login: the authenticated account's shell. The desktop runs
    /// only from a graphical login.
    Text,
    /// The graphical login — the default, and the value an absent store
    /// implies: an authenticated user's session starts the desktop
    /// directly. A machine that cannot run one (no live display service,
    /// no desktop bundle, or no login-screen bundle) degrades to the text
    /// prompt — never an error.
    #[default]
    Graphical,
}

impl LoginType {
    /// The canonical value spelling (`text` / `graphical`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Graphical => "graphical",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set
    /// (values are case-sensitive — the canonical spelling only, so a store
    /// document has exactly one valid form).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "text" => Some(Self::Text),
            "graphical" => Some(Self::Graphical),
            _ => None,
        }
    }
}

/// An on/off machine setting: the master caching switch (`cache.all`), a
/// kill switch and ceiling over every per-class caching mode, and network
/// time (`time.network`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum Switch {
    /// On: caching follows each class's own [`CacheMode`], and the clock is
    /// kept from the network. The default, and the value an absent store
    /// implies.
    #[default]
    On,
    /// Off: every SMARTRAM cache is off regardless of its per-class setting,
    /// or the clock is never set from the network.
    Off,
}

impl Switch {
    /// The canonical value spelling (`on` / `off`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set
    /// (case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Who besides an administrator may change the machine's Wi-Fi
/// (`wireless.control`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum WirelessControl {
    /// Whoever is at the machine: the login session holding its display, or
    /// one on its text console. The default.
    #[default]
    Seat,
    /// An administrator alone; whoever is at the machine reads only.
    Admin,
}

impl WirelessControl {
    /// Every value, in the order a chooser offers them.
    pub const ALL: [Self; 2] = [Self::Seat, Self::Admin];

    /// The canonical value spelling (`seat` / `admin`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seat => "seat",
            Self::Admin => "admin",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|control| control.as_str() == value)
    }
}

/// The spelling of `wireless.country` naming no country.
pub const WORLD_COUNTRY: &str = "world";

/// The country code radios take for the world's rules.
pub const WORLD_ALPHA2: [u8; 2] = *b"XX";

/// The machine's Wi-Fi policy, as the wireless service applies it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WirelessPolicy {
    /// Who besides an administrator may change it.
    pub control: WirelessControl,
    /// The regulatory country, ISO 3166 alpha-2, or [`WORLD_ALPHA2`].
    pub country: [u8; 2],
    /// Whether a network new to the machine is joined from its private
    /// address.
    pub private_address: bool,
}

/// Parse `wireless.country`: `world`, or two capital letters.
fn parse_country(value: &str) -> Result<Option<[u8; 2]>, ConfigError> {
    if value == WORLD_COUNTRY {
        return Ok(None);
    }
    match value.as_bytes() {
        &[first, second]
            if first.is_ascii_uppercase()
                && second.is_ascii_uppercase()
                && [first, second] != WORLD_ALPHA2 =>
        {
            Ok(Some([first, second]))
        }
        _ => Err(ConfigError::InvalidValue),
    }
}

/// A per-class caching mode (`cache.<class>`).
///
/// There is deliberately no `On` variant: a class is never forced to ignore
/// memory pressure — that would break the SMARTRAM reserve invariants
/// (`plans/SMARTRAM.md` section 7). A class is either governed by the
/// pressure governor ([`Auto`](Self::Auto)) or hard-disabled
/// ([`Off`](Self::Off)).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum CacheMode {
    /// The memory-pressure governor manages the class (today's behaviour,
    /// and the value an absent store implies).
    #[default]
    Auto,
    /// The class is hard-disabled: the cache admits and holds nothing.
    Off,
}

impl CacheMode {
    /// The canonical value spelling (`auto` / `off`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set
    /// (case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Whether a class in this mode admits entries. `true` for
    /// [`Auto`](Self::Auto), `false` for [`Off`](Self::Off).
    #[must_use]
    pub const fn admits(self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// The classes of live SMARTRAM cache a per-class switch governs.
///
/// Only classes whose cache exists in the tree today are listed; adding a
/// key for a shelved or future cache would be speculative surface. When a
/// new cache lands, it gains its variant here, its `cache.<class>` key, and
/// its wiring in the same change.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CacheClass {
    /// The clean, rebuildable filesystem cache (`kernel/core::fs::CachedFs`).
    Filesystem,
    /// The whole-disk block-level cache
    /// (`kernel/tairix-kernel::block_cache::BlockCache`).
    Block,
    /// The ARXFS transform (decrypted/decompressed cluster) cache
    /// (`kernel/tairix-kernel::transform_cache::TransformClusterCache`).
    Transform,
    /// The semantic application-launch cache
    /// (`kernel/core::launch_cache::LaunchCache`).
    Semantic,
}

impl CacheClass {
    /// Every cache class, in the canonical listing order.
    pub const ALL: &'static [Self] = &[
        Self::Filesystem,
        Self::Block,
        Self::Transform,
        Self::Semantic,
    ];

    /// The registry key that carries this class's per-class switch.
    #[must_use]
    pub const fn key(self) -> Key {
        match self {
            Self::Filesystem => Key::CacheFilesystem,
            Self::Block => Key::CacheBlock,
            Self::Transform => Key::CacheTransform,
            Self::Semantic => Key::CacheSemantic,
        }
    }
}

/// A stack-wide boolean network switch (`net.ipv4.enabled`,
/// `net.ipv6.enabled`, `net.ipv6.privacy`).
///
/// The value vocabulary is `true` / `false` — the network-configuration
/// spelling (`plans/NETWORK.md` section 6.2), distinct from the caching
/// switches' `on` / `off`, so each store key reads in its own domain's
/// idiom.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NetToggle {
    /// The feature is on (`true`).
    Enabled,
    /// The feature is off (`false`).
    Disabled,
}

impl NetToggle {
    /// The canonical value spelling (`true` / `false`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "true",
            Self::Disabled => "false",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set
    /// (case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "true" => Some(Self::Enabled),
            "false" => Some(Self::Disabled),
            _ => None,
        }
    }

    /// Whether the switch is on.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// The network stack's socket-memory budget (`net.sockets.mem`).
///
/// The bound is *bytes of socket state*, not a count of sockets, because
/// bytes are the resource: a count would have to be provisioned for one
/// workload or the other, refusing idle sockets whose memory is not
/// committed while never actually bounding the memory a few busy
/// connections hold. [`Auto`](Self::Auto), the default, sizes the budget
/// from the RAM the machine has; [`Bytes`](Self::Bytes) is the
/// administrator overriding that for a machine whose workload they know
/// better.
///
/// There is deliberately no `unlimited`: the budget bounds the stack's own
/// heap, and a bound that can be switched off is not a bound.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SocketBudget {
    /// Derive the budget from the machine's usable physical RAM — the
    /// default, and the value an absent store implies.
    #[default]
    Auto,
    /// The administrator's explicit budget, in bytes.
    Bytes(u64),
}

impl SocketBudget {
    /// The budget this policy yields on a machine with `total_ram_bytes`
    /// of usable physical RAM.
    ///
    /// The one place the operator's intent and the machine's size are
    /// combined, so the boot-time deliverer and the live `configure` apply
    /// cannot reach different answers for the same document.
    #[must_use]
    pub fn resolve(self, total_ram_bytes: u64) -> u64 {
        match self {
            Self::Auto => socket_budget_for_ram(total_ram_bytes),
            Self::Bytes(bytes) => bytes,
        }
    }

    /// Decode a value spelling: `auto`, or a byte size with an optional
    /// `K`, `M`, or `G` binary suffix (`64M`).
    ///
    /// A budget outside [`SOCKET_BUDGET_MIN_SETTABLE`] ..=
    /// [`SOCKET_BUDGET_MAX_SETTABLE`] is refused rather than clamped: one
    /// too small to give a single connection a usable window is an outage
    /// an operator should be told about, not handed.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        if value == "auto" {
            return Some(Self::Auto);
        }
        let (digits, scale) = match value.as_bytes().last()? {
            b'K' => (&value[..value.len() - 1], 1024u64),
            b'M' => (&value[..value.len() - 1], 1024 * 1024),
            b'G' => (&value[..value.len() - 1], 1024 * 1024 * 1024),
            _ => (value, 1),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let bytes = digits.parse::<u64>().ok()?.checked_mul(scale)?;
        if !(SOCKET_BUDGET_MIN_SETTABLE..=SOCKET_BUDGET_MAX_SETTABLE).contains(&bytes) {
            return None;
        }
        Some(Self::Bytes(bytes))
    }
}

/// The TCP SYN-flood defence policy (`net.tcp.syncookies`).
///
/// There is deliberately no `Off` variant: an undefended or unbounded SYN
/// queue is a security regression the charter forbids, never a
/// configuration. The choice is only *how eagerly* the stack falls back to
/// stateless cookies.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SynCookies {
    /// Keep a bounded half-open queue and issue stateless cookies only once
    /// it overflows — the default, and the value an absent store implies.
    #[default]
    Auto,
    /// Answer every SYN with a stateless cookie, holding no half-open state
    /// at all (the most aggressive posture, for a host under sustained
    /// flood).
    Always,
}

impl SynCookies {
    /// The canonical value spelling (`auto` / `always`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set
    /// (case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// How much uptime passes between steady-state clock re-queries
/// (`time.refresh`).
///
/// A closed set rather than a free-form span: the point of the cadence is
/// politeness to a public time server, and an operator must not be able to
/// spell a value that abuses one. The client's own hard poll floor still
/// applies on top.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum RefreshCadence {
    /// Every six hours of uptime.
    SixHours,
    /// Every twelve hours of uptime.
    TwelveHours,
    /// Once a day of uptime — the default.
    #[default]
    Daily,
    /// Every two days of uptime.
    TwoDays,
    /// Every seven days of uptime.
    Weekly,
}

impl RefreshCadence {
    /// The canonical value spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SixHours => "6h",
            Self::TwelveHours => "12h",
            Self::Daily => "1d",
            Self::TwoDays => "2d",
            Self::Weekly => "7d",
        }
    }

    /// Decode a value spelling; `None` for anything outside the closed set.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.as_str() == value)
    }

    /// Every cadence, in canonical listing order.
    pub const ALL: &'static [Self] = &[
        Self::SixHours,
        Self::TwelveHours,
        Self::Daily,
        Self::TwoDays,
        Self::Weekly,
    ];

    /// The span this cadence names.
    #[must_use]
    pub const fn interval(self) -> Duration64 {
        const HOUR: i64 = 3_600;
        Duration64::from_secs(match self {
            Self::SixHours => 6 * HOUR,
            Self::TwelveHours => 12 * HOUR,
            Self::Daily => 24 * HOUR,
            Self::TwoDays => 48 * HOUR,
            Self::Weekly => 7 * 24 * HOUR,
        })
    }
}

/// One key of the closed configuration registry.
///
/// Adding a key means adding a variant here, its row in [`Key::ALL`], its
/// field on [`SystemConfig`], and its arms below — the compiler then forces
/// every consumer to state what the new key means for it. There is no
/// free-form key namespace: an unknown key fails closed at parse and at
/// `configure`-time alike.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Key {
    /// `os.loginType` — the login service's boot-default session type.
    LoginType,
    /// `os.hostname` — the machine's host name.
    Hostname,
    /// `cache.all` — the master caching switch / ceiling.
    CacheAll,
    /// `cache.filesystem` — the filesystem cache's per-class switch.
    CacheFilesystem,
    /// `cache.block` — the block cache's per-class switch.
    CacheBlock,
    /// `cache.transform` — the transform cache's per-class switch.
    CacheTransform,
    /// `cache.semantic` — the launch cache's per-class switch.
    CacheSemantic,
    /// `net.ipv4.enabled` — the stack-wide IPv4 address-family switch.
    NetIpv4Enabled,
    /// `net.ipv6.enabled` — the stack-wide IPv6 address-family switch.
    NetIpv6Enabled,
    /// `net.ipv6.privacy` — RFC 8981 temporary (privacy) IPv6 addresses.
    NetIpv6Privacy,
    /// `net.tcp.syncookies` — the TCP SYN-flood defence policy.
    NetTcpSynCookies,
    /// `net.tcp.keepalive` — the stack-wide TCP keepalive switch.
    NetTcpKeepalive,
    /// `net.tcp.ecn` — the stack-wide RFC 3168 TCP ECN switch.
    NetTcpEcn,
    /// `net.sockets.mem` — the socket-memory budget.
    NetSocketsMem,
    /// `wireless.control` — who besides an administrator may change the
    /// machine's Wi-Fi.
    WirelessControl,
    /// `wireless.country` — the regulatory rules every radio applies.
    WirelessCountry,
    /// `wireless.private-address` — whether a new network is joined from
    /// its private address.
    WirelessPrivateAddress,
    /// `smb.dialect.floor` — the oldest SMB dialect any connection settles
    /// on.
    SmbDialectFloor,
    /// `time.servers` — the network time servers the operator named, which
    /// outrank every other source the clock service would otherwise use.
    TimeServers,
    /// `time.refresh` — the steady-state clock re-query cadence.
    TimeRefresh,
    /// `time.network` — whether the clock is kept from the network at all.
    TimeNetwork,
    /// `time.zone` — the civil time zone the machine keeps.
    TimeZone,
    /// `input.mouse.debounce` — the pointer-button chatter window, in whole
    /// milliseconds.
    InputMouseDebounce,
    /// `audio.output` — the sink the machine prefers as the default.
    AudioOutput,
    /// `audio.input` — the source the machine prefers as the default.
    AudioInput,
    /// `audio.level` — the level every sink and source starts at.
    AudioLevel,
    /// `cooling.fan.mode` — how the CPU fan is switched.
    CoolingFanMode,
    /// `cooling.fan.line` — the header line the fan is wired to.
    CoolingFanLine,
    /// `cooling.fan.signal` — which level of the line runs the fan.
    CoolingFanSignal,
    /// `cooling.fan.start` — the temperature an automatic fan starts at.
    CoolingFanStart,
    /// `cooling.fan.hysteresis` — how far a running automatic fan cools the
    /// processor before it stops.
    CoolingFanHysteresis,
}

impl Key {
    /// Every registry key, in the canonical listing (and render) order.
    pub const ALL: &'static [Self] = &[
        Self::LoginType,
        Self::Hostname,
        Self::CacheAll,
        Self::CacheFilesystem,
        Self::CacheBlock,
        Self::CacheTransform,
        Self::CacheSemantic,
        Self::NetIpv4Enabled,
        Self::NetIpv6Enabled,
        Self::NetIpv6Privacy,
        Self::NetTcpSynCookies,
        Self::NetTcpKeepalive,
        Self::NetTcpEcn,
        Self::NetSocketsMem,
        Self::WirelessControl,
        Self::WirelessCountry,
        Self::WirelessPrivateAddress,
        Self::SmbDialectFloor,
        Self::TimeServers,
        Self::TimeRefresh,
        Self::TimeNetwork,
        Self::TimeZone,
        Self::InputMouseDebounce,
        Self::AudioOutput,
        Self::AudioInput,
        Self::AudioLevel,
        Self::CoolingFanMode,
        Self::CoolingFanLine,
        Self::CoolingFanSignal,
        Self::CoolingFanStart,
        Self::CoolingFanHysteresis,
    ];

    /// Whether this key belongs to the stack-wide `net.*` family, and so
    /// changes the policy the network stack runs on.
    ///
    /// Matched exhaustively rather than by name prefix, so a new key must
    /// state which family it joins instead of inheriting one from its
    /// spelling.
    #[must_use]
    pub const fn is_network(self) -> bool {
        match self {
            Self::NetIpv4Enabled
            | Self::NetIpv6Enabled
            | Self::NetIpv6Privacy
            | Self::NetTcpSynCookies
            | Self::NetTcpKeepalive
            | Self::NetTcpEcn
            | Self::NetSocketsMem => true,
            // The wireless service applies these, not the stack.
            Self::WirelessControl
            | Self::WirelessCountry
            | Self::WirelessPrivateAddress
            | Self::LoginType
            | Self::Hostname
            | Self::CacheAll
            | Self::CacheFilesystem
            | Self::CacheBlock
            | Self::CacheTransform
            | Self::CacheSemantic
            | Self::SmbDialectFloor
            | Self::TimeServers
            | Self::TimeRefresh
            | Self::TimeNetwork
            | Self::TimeZone
            | Self::InputMouseDebounce
            | Self::AudioOutput
            | Self::AudioInput
            | Self::AudioLevel
            | Self::CoolingFanMode
            | Self::CoolingFanLine
            | Self::CoolingFanSignal
            | Self::CoolingFanStart
            | Self::CoolingFanHysteresis => false,
        }
    }

    /// Whether this key belongs to the machine's audio baseline, which the
    /// device manager carries to the audio service when it reads the store.
    #[must_use]
    pub const fn is_audio(self) -> bool {
        matches!(
            self,
            Self::AudioOutput | Self::AudioInput | Self::AudioLevel
        )
    }

    /// The canonical key spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LoginType => "os.loginType",
            Self::Hostname => "os.hostname",
            Self::CacheAll => "cache.all",
            Self::CacheFilesystem => "cache.filesystem",
            Self::CacheBlock => "cache.block",
            Self::CacheTransform => "cache.transform",
            Self::CacheSemantic => "cache.semantic",
            Self::NetIpv4Enabled => "net.ipv4.enabled",
            Self::NetIpv6Enabled => "net.ipv6.enabled",
            Self::NetIpv6Privacy => "net.ipv6.privacy",
            Self::NetTcpSynCookies => "net.tcp.syncookies",
            Self::NetTcpKeepalive => "net.tcp.keepalive",
            Self::NetTcpEcn => "net.tcp.ecn",
            Self::NetSocketsMem => "net.sockets.mem",
            Self::WirelessControl => "wireless.control",
            Self::WirelessCountry => "wireless.country",
            Self::WirelessPrivateAddress => "wireless.private-address",
            Self::SmbDialectFloor => "smb.dialect.floor",
            Self::InputMouseDebounce => "input.mouse.debounce",
            Self::TimeServers => "time.servers",
            Self::TimeRefresh => "time.refresh",
            Self::TimeNetwork => "time.network",
            Self::TimeZone => "time.zone",
            Self::AudioOutput => "audio.output",
            Self::AudioInput => "audio.input",
            Self::AudioLevel => "audio.level",
            Self::CoolingFanMode => "cooling.fan.mode",
            Self::CoolingFanLine => "cooling.fan.line",
            Self::CoolingFanSignal => "cooling.fan.signal",
            Self::CoolingFanStart => "cooling.fan.start",
            Self::CoolingFanHysteresis => "cooling.fan.hysteresis",
        }
    }

    /// Decode a key spelling; `None` for anything outside the registry
    /// (keys are case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|key| key.name() == name)
    }

    /// What the key accepts, for diagnostics and the `configure` listing.
    #[must_use]
    pub const fn shape(self) -> ValueShape {
        ValueShape::Closed(match self {
            Self::LoginType => &["text", "graphical"],
            Self::CacheAll | Self::TimeNetwork | Self::WirelessPrivateAddress => &["on", "off"],
            Self::WirelessControl => &["seat", "admin"],
            Self::WirelessCountry => {
                return ValueShape::Free("`world`, or an ISO 3166 country code such as `GB`")
            }
            Self::CacheFilesystem
            | Self::CacheBlock
            | Self::CacheTransform
            | Self::CacheSemantic => &["auto", "off"],
            Self::NetIpv4Enabled | Self::NetIpv6Enabled | Self::NetIpv6Privacy => {
                &["true", "false"]
            }
            Self::NetTcpSynCookies => &["auto", "always"],
            Self::NetTcpKeepalive | Self::NetTcpEcn => &["true", "false"],
            Self::SmbDialectFloor => &SMB_DIALECT_FLOORS,
            Self::TimeRefresh => &["6h", "12h", "1d", "2d", "7d"],
            Self::NetSocketsMem => return ValueShape::Free("`auto`, or a byte size such as `64M`"),
            Self::Hostname => {
                return ValueShape::Free("a host name such as `desk` or `desk.example.org`")
            }
            Self::TimeServers => {
                return ValueShape::Free("`none`, or a comma-separated list of host names")
            }
            Self::TimeZone => {
                return ValueShape::Free("`default`, or a zone's IANA name such as `Europe/London`")
            }
            Self::InputMouseDebounce => {
                return ValueShape::Free("whole milliseconds, `0` to disable, at most 100")
            }
            Self::AudioOutput | Self::AudioInput => {
                return ValueShape::Free("`auto`, or an endpoint's location as `audioctl` lists it")
            }
            Self::AudioLevel => {
                return ValueShape::Free("decibels at or below `0dB`, such as `-12dB` or `-6.5dB`")
            }
            Self::CoolingFanMode => &["off", "on", "auto"],
            Self::CoolingFanSignal => &["active-high", "active-low"],
            Self::CoolingFanLine => return ValueShape::Free("`none`, or a GPIO line from 0 to 63"),
            Self::CoolingFanStart => {
                return ValueShape::Free("whole degrees Celsius from 40 to 85")
            }
            Self::CoolingFanHysteresis => {
                return ValueShape::Free("whole degrees Celsius from 2 to 20")
            }
        })
    }
}

/// Render a byte size in the largest binary unit that divides it exactly,
/// so a value round-trips through [`SocketBudget::from_value`] as the
/// operator would have written it.
fn render_byte_size(bytes: u64) -> String {
    let mut buf = [0u8; 20];
    for (scale, suffix) in [(1024 * 1024 * 1024, "G"), (1024 * 1024, "M"), (1024, "K")] {
        if bytes.is_multiple_of(scale) {
            let mut out = String::from(tairix_util::fmt::format_u64(bytes / scale, &mut buf));
            out.push_str(suffix);
            return out;
        }
    }
    String::from(tairix_util::fmt::format_u64(bytes, &mut buf))
}

/// The spelling of `time.zone` naming no zone: the zone store's default.
pub const DEFAULT_ZONE: &str = "default";

/// The machine's host name (`os.hostname`): dot-separated host labels (RFC
/// 1123), at most [`HOSTNAME_MAX`](tairix_abi::sysinfo::HOSTNAME_MAX)
/// octets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hostname(String);

impl Hostname {
    /// `name`, when it is a host name.
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        tairix_abi::sysinfo::is_host_name(name.as_bytes()).then(|| Self(String::from(name)))
    }

    /// Its spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Hostname {
    /// The name of a machine no administrator has named.
    fn default() -> Self {
        Self(String::from(tairix_abi::sysinfo::DEFAULT_HOSTNAME))
    }
}

/// The spelling of "no preference" for an `audio.*` device key.
const AUTO: &str = "auto";

/// `smb.dialect.floor`'s value set, oldest first.
const SMB_DIALECT_FLOORS: [&str; DialectFloor::ALL.len()] = {
    let mut names = [""; DialectFloor::ALL.len()];
    let mut at = 0;
    while at < names.len() {
        names[at] = DialectFloor::ALL[at].as_str();
        at += 1;
    }
    names
};

/// Parse `audio.output` or `audio.input`: `auto`, or a location in its one
/// canonical spelling.
fn parse_location(value: &str) -> Result<Option<AudioLocation>, ConfigError> {
    if value == AUTO {
        return Ok(None);
    }
    AudioLocation::parse(value)
        .map(Some)
        .map_err(|_| ConfigError::InvalidValue)
}

fn render_location(location: Option<AudioLocation>) -> String {
    location.map_or_else(|| String::from(AUTO), |place| alloc::format!("{place}"))
}

/// Parse a bare decimal count within `range`.
///
/// Rejects anything that is not a bare decimal count, and any count outside
/// `range`, rather than clamping: an operator who asked for a value the
/// system will not honour is told so.
fn parse_whole(value: &str, range: core::ops::RangeInclusive<u16>) -> Result<u16, ConfigError> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::InvalidValue);
    }
    let count: u16 = value.parse().map_err(|_| ConfigError::InvalidValue)?;
    if !range.contains(&count) {
        return Err(ConfigError::InvalidValue);
    }
    Ok(count)
}

/// Parse a whole number of degrees Celsius within `range`.
fn parse_celsius(value: &str, range: &core::ops::RangeInclusive<u8>) -> Result<u8, ConfigError> {
    let celsius = parse_whole(value, u16::from(*range.start())..=u16::from(*range.end()))?;
    u8::try_from(celsius).map_err(|_| ConfigError::InvalidValue)
}

/// The spelling of `cooling.fan.line` naming no line.
const NO_FAN_LINE: &str = "none";

/// Parse `cooling.fan.line`: `none`, or a line the header's width can name.
fn parse_fan_line(value: &str) -> Result<Option<u8>, ConfigError> {
    if value == NO_FAN_LINE {
        return Ok(None);
    }
    let most = u16::try_from(GPIO_HEADER_LINES_MAX - 1).map_err(|_| ConfigError::InvalidValue)?;
    let line = parse_whole(value, 0..=most)?;
    u8::try_from(line)
        .map(Some)
        .map_err(|_| ConfigError::InvalidValue)
}

/// The canonical spelling of a fan mode (`cooling.fan.mode`).
#[must_use]
pub const fn fan_mode_value(mode: FanMode) -> &'static str {
    match mode {
        FanMode::Off => "off",
        FanMode::On => "on",
        FanMode::Automatic => "auto",
    }
}

fn fan_mode_from(value: &str) -> Option<FanMode> {
    FanMode::ALL
        .into_iter()
        .find(|mode| fan_mode_value(*mode) == value)
}

/// The canonical spelling of a fan's signal polarity (`cooling.fan.signal`).
#[must_use]
pub const fn fan_signal_value(polarity: Polarity) -> &'static str {
    match polarity {
        Polarity::ActiveHigh => "active-high",
        Polarity::ActiveLow => "active-low",
    }
}

fn fan_signal_from(value: &str) -> Option<Polarity> {
    Polarity::ALL
        .into_iter()
        .find(|polarity| fan_signal_value(*polarity) == value)
}

/// Why a store text (or a single setting) was refused.
///
/// Every variant is a fail-closed refusal: the parser yields no
/// [`SystemConfig`] and a writer applies nothing, rather than guess at a
/// malformed or partial intent.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// The store text is longer than [`MAX_CONFIG_LEN`].
    TooLong,
    /// A line names a key outside the closed registry.
    UnknownKey,
    /// A line's value is outside its key's closed value set.
    InvalidValue,
    /// A registry key appeared more than once.
    DuplicateKey,
    /// A line names a key but carries no value.
    MissingValue,
    /// A `time.servers` list names more than [`MAX_TIME_SERVERS`] servers.
    TooManyTimeServers,
}

/// A refused store text, and the line that raised the refusal.
pub type ParseError = Located<ConfigError>;

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::TooLong => "configuration exceeds the maximum length",
            Self::UnknownKey => "configuration names an unknown key",
            Self::InvalidValue => "a configuration value is outside its key's set",
            Self::DuplicateKey => "configuration repeats a key",
            Self::MissingValue => "a configuration key is missing its value",
            Self::TooManyTimeServers => "configuration names too many time servers",
        };
        f.write_str(message)
    }
}

/// A parsed, validated system configuration.
///
/// [`SystemConfig::default`] is the configuration an **absent** store
/// implies — every key at its documented default — so a consumer that finds
/// no store file (a fresh installation, a boot before the root unlock) runs
/// on defaults without a special case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemConfig {
    /// The login service's boot-default session type (`os.loginType`).
    pub login_type: LoginType,
    /// The machine's host name (`os.hostname`).
    pub hostname: Hostname,
    /// The master caching switch (`cache.all`): a ceiling over every
    /// per-class mode below.
    pub cache_all: Switch,
    /// The filesystem cache's per-class switch (`cache.filesystem`).
    pub cache_filesystem: CacheMode,
    /// The block cache's per-class switch (`cache.block`).
    pub cache_block: CacheMode,
    /// The transform cache's per-class switch (`cache.transform`).
    pub cache_transform: CacheMode,
    /// The launch cache's per-class switch (`cache.semantic`).
    pub cache_semantic: CacheMode,
    /// The stack-wide IPv4 address-family switch (`net.ipv4.enabled`).
    /// Enabled by default.
    pub net_ipv4_enabled: NetToggle,
    /// The stack-wide IPv6 address-family switch (`net.ipv6.enabled`).
    /// Enabled by default.
    pub net_ipv6_enabled: NetToggle,
    /// Whether the stack forms RFC 8981 temporary (privacy) IPv6 addresses
    /// (`net.ipv6.privacy`). Disabled by default — the stable SLAAC address
    /// only, unless the operator opts in.
    pub net_ipv6_privacy: NetToggle,
    /// The TCP SYN-flood defence policy (`net.tcp.syncookies`).
    pub net_tcp_syncookies: SynCookies,
    /// Whether TCP connections send RFC 9293 §3.8.4 keepalive probes on an
    /// idle link (`net.tcp.keepalive`). Disabled by default (RFC 1122
    /// §4.2.3.6): an idle connection is never probed unless the operator opts
    /// in.
    pub net_tcp_keepalive: NetToggle,
    /// Whether TCP connections negotiate RFC 3168 Explicit Congestion
    /// Notification (`net.tcp.ecn`). Disabled by default: connections are
    /// Not-ECT unless the operator opts in.
    pub net_tcp_ecn: NetToggle,
    /// The socket-memory budget (`net.sockets.mem`). Derived from the
    /// machine's RAM by default.
    pub net_sockets_mem: SocketBudget,
    /// Who besides an administrator may change the machine's Wi-Fi
    /// (`wireless.control`).
    pub wireless_control: WirelessControl,
    /// The regulatory country every radio applies (`wireless.country`),
    /// or [`None`] for the world's rules.
    pub wireless_country: Option<[u8; 2]>,
    /// Whether a network new to the machine is joined from its private
    /// address (`wireless.private-address`). On by default.
    pub wireless_private_address: Switch,
    /// The oldest SMB dialect any connection settles on
    /// (`smb.dialect.floor`); SMB 3.0 by default.
    pub smb_dialect_floor: DialectFloor,
    /// The network time servers the operator named (`time.servers`), in
    /// configured order. Empty by default, meaning no operator preference —
    /// the clock service then prefers what DHCP offered and falls back to its
    /// own built-in servers, so an empty list is not a machine that never
    /// queries.
    ///
    /// A store document's list is validated as it is parsed or `set`; a
    /// programmatic caller assembling one directly is responsible for the
    /// same bounds, exactly as it is for every other field here.
    pub time_servers: Vec<String>,
    /// The pointer-button chatter window in whole milliseconds
    /// (`input.mouse.debounce`); `0` disables the filter.
    pub input_mouse_debounce_ms: u16,
    /// The steady-state clock re-query cadence (`time.refresh`).
    pub time_refresh: RefreshCadence,
    /// Whether the clock is kept from the network (`time.network`). On by
    /// default; off, the clock service still reads the board's clock chip.
    pub time_network: Switch,
    /// The civil time zone the machine keeps (`time.zone`), or `None` for the
    /// zone store's own default.
    pub time_zone: Option<ZoneName>,
    /// The sink the machine prefers as the default (`audio.output`), or
    /// [`None`] for the first bound.
    pub audio_output: Option<AudioLocation>,
    /// The source the machine prefers as the default (`audio.input`), or
    /// [`None`] for the first bound.
    pub audio_input: Option<AudioLocation>,
    /// The level every sink and source starts at (`audio.level`).
    pub audio_level: AudioGain,
    /// The CPU fan's policy (`cooling.fan.*`): off, with no line chosen, by
    /// default.
    pub cooling_fan: FanPolicy,
}

impl Default for SystemConfig {
    /// The configuration an **absent** store implies: graphical login,
    /// every cache enabled, both address families enabled, IPv6 privacy
    /// addresses off, and the `auto` SYN-cookie policy. Written by hand
    /// because the per-field defaults are not uniform (IPv6 privacy and TCP
    /// keepalive default *off* while the family switches default *on*), so
    /// a blanket derive would be wrong.
    fn default() -> Self {
        Self {
            login_type: LoginType::default(),
            hostname: Hostname::default(),
            cache_all: Switch::default(),
            cache_filesystem: CacheMode::default(),
            cache_block: CacheMode::default(),
            cache_transform: CacheMode::default(),
            cache_semantic: CacheMode::default(),
            net_ipv4_enabled: NetToggle::Enabled,
            net_ipv6_enabled: NetToggle::Enabled,
            net_ipv6_privacy: NetToggle::Disabled,
            net_tcp_syncookies: SynCookies::default(),
            net_tcp_keepalive: NetToggle::Disabled,
            net_tcp_ecn: NetToggle::Disabled,
            net_sockets_mem: SocketBudget::default(),
            wireless_control: WirelessControl::default(),
            wireless_country: None,
            wireless_private_address: Switch::On,
            smb_dialect_floor: DialectFloor::default(),
            time_servers: Vec::new(),
            time_refresh: RefreshCadence::default(),
            time_network: Switch::default(),
            time_zone: None,
            input_mouse_debounce_ms: DEFAULT_CLICK_DEBOUNCE_MS,
            audio_output: None,
            audio_input: None,
            audio_level: AudioGain::UNITY,
            cooling_fan: FanPolicy::default(),
        }
    }
}

impl SystemConfig {
    /// The stack-wide network policy these `net.*` keys describe, in the
    /// wire form the network stack's admin endpoint accepts, for a machine
    /// carrying `total_ram_bytes` of usable physical RAM.
    ///
    /// The one mapping from this document to that message, so every
    /// deliverer — the device manager at boot, `configure` when it changes a
    /// key — hands the stack the same policy for the same document.
    ///
    /// RAM is an argument because the document alone cannot decide a
    /// *capacity*: `net.sockets.mem auto` means "size it for this machine",
    /// and the network stack is the parsing sandbox, so it can read neither
    /// the document nor the machine. Both deliverers read the same ungated
    /// System Information API total and so reach the same answer; a
    /// `total_ram_bytes` of zero means the figure is not known yet and
    /// yields the smallest supported machine's capacity, never none.
    #[must_use]
    pub fn network_settings(&self, total_ram_bytes: u64) -> NetworkSettings {
        NetworkSettings {
            ipv4_enabled: self.net_ipv4_enabled.is_enabled(),
            ipv6_enabled: self.net_ipv6_enabled.is_enabled(),
            syncookies_always: matches!(self.net_tcp_syncookies, SynCookies::Always),
            ipv6_privacy: self.net_ipv6_privacy.is_enabled(),
            tcp_keepalive: self.net_tcp_keepalive.is_enabled(),
            tcp_ecn: self.net_tcp_ecn.is_enabled(),
            socket_budget_bytes: self.net_sockets_mem.resolve(total_ram_bytes),
        }
    }

    /// The machine's audio baseline these `audio.*` keys describe, in the
    /// form the audio service adopts.
    #[must_use]
    pub const fn audio_baseline(&self) -> AudioBaseline {
        AudioBaseline {
            output: self.audio_output,
            input: self.audio_input,
            level: self.audio_level,
        }
    }

    /// Parse and validate a store `text`.
    ///
    /// # Errors
    ///
    /// The first [`ConfigError`], at the line that raised it: `text` exceeds
    /// [`MAX_CONFIG_LEN`] (the whole document), or a line names a key
    /// outside the registry, carries a value outside its key's set, repeats
    /// a key, or gives a key no value. The parser fails closed: a store it
    /// cannot fully understand yields no [`SystemConfig`].
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() > MAX_CONFIG_LEN {
            return Err(ParseError::whole(ConfigError::TooLong));
        }

        let mut config = Self::default();
        let mut seen = [false; Key::ALL.len()];

        for (index, raw) in text.lines().enumerate() {
            let Some(setting) = setting_line(raw) else {
                continue;
            };
            let refused = |kind| ParseError::at(index + 1, kind);
            let key = Key::from_name(setting.key).ok_or(refused(ConfigError::UnknownKey))?;
            let value = setting.value.ok_or(refused(ConfigError::MissingValue))?;

            let slot = Key::ALL
                .iter()
                .position(|k| *k == key)
                .ok_or(refused(ConfigError::UnknownKey))?;
            if seen[slot] {
                return Err(refused(ConfigError::DuplicateKey));
            }
            seen[slot] = true;

            config.set(key, value).map_err(refused)?;
        }

        Ok(config)
    }

    /// The current value of `key`, in its canonical spelling.
    #[must_use]
    pub fn render_value(&self, key: Key) -> String {
        match key {
            Key::TimeServers => render_time_servers(&self.time_servers),
            Key::Hostname => String::from(self.hostname.as_str()),
            Key::TimeZone => String::from(
                self.time_zone
                    .as_ref()
                    .map_or(DEFAULT_ZONE, ZoneName::as_str),
            ),
            Key::InputMouseDebounce => {
                let mut buf = [0u8; 12];
                String::from(tairix_util::fmt::format_usize(
                    usize::from(self.input_mouse_debounce_ms),
                    &mut buf,
                ))
            }
            Key::NetSocketsMem => match self.net_sockets_mem {
                SocketBudget::Auto => String::from("auto"),
                SocketBudget::Bytes(bytes) => render_byte_size(bytes),
            },
            Key::WirelessCountry => self.wireless_country.map_or_else(
                || String::from(WORLD_COUNTRY),
                |alpha2| alpha2.iter().map(|&letter| char::from(letter)).collect(),
            ),
            Key::AudioOutput => render_location(self.audio_output),
            Key::AudioInput => render_location(self.audio_input),
            Key::AudioLevel => alloc::format!("{}", self.audio_level),
            Key::CoolingFanLine => self.cooling_fan.line().map_or_else(
                || String::from(NO_FAN_LINE),
                |line| alloc::format!("{line}"),
            ),
            Key::CoolingFanStart => alloc::format!("{}", self.cooling_fan.start_celsius()),
            Key::CoolingFanHysteresis => {
                alloc::format!("{}", self.cooling_fan.hysteresis_celsius())
            }
            _ => String::from(self.closed_value(key)),
        }
    }

    /// The canonical spelling of a closed-set key's current value.
    ///
    /// [`Key::TimeServers`] is the one key whose value is not a fixed
    /// spelling, so it is rendered by [`Self::render_value`] instead; asking
    /// for it here yields its "no servers" spelling rather than a fiction.
    const fn closed_value(&self, key: Key) -> &'static str {
        match key {
            Key::TimeServers => NO_TIME_SERVERS,
            Key::TimeZone => DEFAULT_ZONE,
            // Rendered by `render_value`; no fixed spelling exists.
            Key::Hostname
            | Key::InputMouseDebounce
            | Key::AudioLevel
            | Key::CoolingFanStart
            | Key::CoolingFanHysteresis => "",
            // `none` has a spelling; a line is rendered by `render_value`.
            Key::CoolingFanLine => NO_FAN_LINE,
            Key::CoolingFanMode => fan_mode_value(self.cooling_fan.mode()),
            Key::CoolingFanSignal => fan_signal_value(self.cooling_fan.polarity()),
            // `auto` has a spelling; an explicit budget is rendered as a
            // byte size by `render_value`.
            Key::NetSocketsMem => "auto",
            Key::TimeRefresh => self.time_refresh.as_str(),
            Key::TimeNetwork => self.time_network.as_str(),
            Key::LoginType => self.login_type.as_str(),
            Key::CacheAll => self.cache_all.as_str(),
            Key::CacheFilesystem => self.cache_filesystem.as_str(),
            Key::CacheBlock => self.cache_block.as_str(),
            Key::CacheTransform => self.cache_transform.as_str(),
            Key::CacheSemantic => self.cache_semantic.as_str(),
            Key::NetIpv4Enabled => self.net_ipv4_enabled.as_str(),
            Key::NetIpv6Enabled => self.net_ipv6_enabled.as_str(),
            Key::NetIpv6Privacy => self.net_ipv6_privacy.as_str(),
            Key::NetTcpSynCookies => self.net_tcp_syncookies.as_str(),
            Key::NetTcpKeepalive => self.net_tcp_keepalive.as_str(),
            Key::NetTcpEcn => self.net_tcp_ecn.as_str(),
            Key::SmbDialectFloor => self.smb_dialect_floor.as_str(),
            Key::WirelessControl => self.wireless_control.as_str(),
            Key::WirelessPrivateAddress => self.wireless_private_address.as_str(),
            // `world` has a spelling; a country is rendered by `render_value`.
            Key::WirelessCountry => WORLD_COUNTRY,
            // Rendered by `render_value`: a location has no fixed spelling,
            // and `auto` is the absent preference's.
            Key::AudioOutput | Key::AudioInput => AUTO,
        }
    }

    /// The **effective** caching mode for `class`, applying the master
    /// ceiling: [`CacheMode::Off`] whenever `cache.all` is
    /// [`Switch::Off`], otherwise the class's own configured mode.
    ///
    /// This is the one canonical interpretation of the two persisted keys —
    /// deterministic and fail-closed: the master `off` disables everything,
    /// a per-class `off` disables just that class, and they can never
    /// contradict ambiguously.
    #[must_use]
    pub const fn effective_cache(&self, class: CacheClass) -> CacheMode {
        if matches!(self.cache_all, Switch::Off) {
            return CacheMode::Off;
        }
        match class {
            CacheClass::Filesystem => self.cache_filesystem,
            CacheClass::Block => self.cache_block,
            CacheClass::Transform => self.cache_transform,
            CacheClass::Semantic => self.cache_semantic,
        }
    }

    /// The machine's Wi-Fi policy these `wireless.*` keys describe.
    #[must_use]
    pub fn wireless_policy(&self) -> WirelessPolicy {
        WirelessPolicy {
            control: self.wireless_control,
            country: self.wireless_country.unwrap_or(WORLD_ALPHA2),
            private_address: self.wireless_private_address == Switch::On,
        }
    }

    /// Set `key` to the setting `value` names.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::InvalidValue`] when `value` is outside the
    /// key's closed set; the configuration is left unchanged (never
    /// partially applied).
    pub fn set(&mut self, key: Key, value: &str) -> Result<(), ConfigError> {
        match key {
            Key::LoginType => {
                self.login_type = LoginType::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::Hostname => {
                self.hostname = Hostname::new(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CacheAll => {
                self.cache_all = Switch::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CacheFilesystem => {
                self.cache_filesystem =
                    CacheMode::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CacheBlock => {
                self.cache_block = CacheMode::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CacheTransform => {
                self.cache_transform =
                    CacheMode::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CacheSemantic => {
                self.cache_semantic =
                    CacheMode::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetIpv4Enabled => {
                self.net_ipv4_enabled =
                    NetToggle::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetIpv6Enabled => {
                self.net_ipv6_enabled =
                    NetToggle::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetIpv6Privacy => {
                self.net_ipv6_privacy =
                    NetToggle::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetTcpSynCookies => {
                self.net_tcp_syncookies =
                    SynCookies::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetTcpKeepalive => {
                self.net_tcp_keepalive =
                    NetToggle::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::NetTcpEcn => {
                self.net_tcp_ecn = NetToggle::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::SmbDialectFloor => {
                self.smb_dialect_floor =
                    DialectFloor::from_name(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::WirelessControl => {
                self.wireless_control =
                    WirelessControl::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::WirelessCountry => self.wireless_country = parse_country(value)?,
            Key::WirelessPrivateAddress => {
                self.wireless_private_address =
                    Switch::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::TimeServers => {
                self.time_servers = parse_time_servers(value)?;
            }
            Key::TimeRefresh => {
                self.time_refresh =
                    RefreshCadence::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::TimeNetwork => {
                self.time_network = Switch::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::TimeZone => {
                self.time_zone = if value == DEFAULT_ZONE {
                    None
                } else {
                    Some(ZoneName::new(value).ok_or(ConfigError::InvalidValue)?)
                };
            }
            Key::NetSocketsMem => {
                self.net_sockets_mem =
                    SocketBudget::from_value(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::InputMouseDebounce => {
                self.input_mouse_debounce_ms = parse_whole(value, 0..=MAX_CLICK_DEBOUNCE_MS)?;
            }
            Key::AudioOutput => self.audio_output = parse_location(value)?,
            Key::AudioInput => self.audio_input = parse_location(value)?,
            Key::AudioLevel => {
                self.audio_level =
                    AudioGain::parse(value).map_err(|_| ConfigError::InvalidValue)?;
            }
            Key::CoolingFanMode
            | Key::CoolingFanLine
            | Key::CoolingFanSignal
            | Key::CoolingFanStart
            | Key::CoolingFanHysteresis => self.cooling_fan = self.fan_with(key, value)?,
        }
        Ok(())
    }

    /// The fan policy with the one `cooling.fan.*` `key` set to `value`.
    fn fan_with(&self, key: Key, value: &str) -> Result<FanPolicy, ConfigError> {
        let fan = self.cooling_fan;
        let (mut mode, mut line, mut polarity) = (fan.mode(), fan.line(), fan.polarity());
        let (mut start, mut hysteresis) = (fan.start_celsius(), fan.hysteresis_celsius());
        match key {
            Key::CoolingFanMode => mode = fan_mode_from(value).ok_or(ConfigError::InvalidValue)?,
            Key::CoolingFanLine => line = parse_fan_line(value)?,
            Key::CoolingFanSignal => {
                polarity = fan_signal_from(value).ok_or(ConfigError::InvalidValue)?;
            }
            Key::CoolingFanStart => start = parse_celsius(value, &FAN_START_CELSIUS)?,
            Key::CoolingFanHysteresis => {
                hysteresis = parse_celsius(value, &FAN_HYSTERESIS_CELSIUS)?;
            }
            _ => return Err(ConfigError::UnknownKey),
        }
        FanPolicy::new(mode, line, polarity, start, hysteresis)
            .map_err(|_| ConfigError::InvalidValue)
    }

    /// Render the canonical store text: the explanatory header comment and
    /// one `key value` line per registry key, in [`Key::ALL`] order.
    ///
    /// Every key is written — including keys still at their default — so
    /// the document a user opens always shows the whole registry, and a
    /// render/parse round trip is exact.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::from(
            "# TAIRiX boot-time system configuration.\n\
             # Written by the settings service. One `key value` setting per\n\
             # line.\n",
        );
        for key in Key::ALL {
            out.push_str(key.name());
            out.push(' ');
            out.push_str(&self.render_value(*key));
            out.push('\n');
        }
        out
    }
}

/// Parse a `time.servers` value into its validated list.
///
/// # Errors
///
/// [`ConfigError::TooManyTimeServers`] above [`MAX_TIME_SERVERS`], or
/// [`ConfigError::InvalidValue`] for an entry that is empty, over-long,
/// duplicated, or spelled with a byte no host operand may contain.
fn parse_time_servers(value: &str) -> Result<Vec<String>, ConfigError> {
    if value == NO_TIME_SERVERS {
        return Ok(Vec::new());
    }
    let mut out: Vec<String> = Vec::new();
    for entry in value.split(',').map(str::trim) {
        if !is_host_operand(entry) || out.iter().any(|seen| seen == entry) {
            return Err(ConfigError::InvalidValue);
        }
        if out.len() == MAX_TIME_SERVERS {
            return Err(ConfigError::TooManyTimeServers);
        }
        out.push(String::from(entry));
    }
    Ok(out)
}

/// Whether `entry` is spelled as a host operand: a bounded, non-empty run of
/// the bytes a DNS name or an address literal is written with.
///
/// A shape check, not a resolution: whether the name exists is the resolver's
/// answer at use time, and `none` is refused because it is the list's own
/// "no servers" spelling.
fn is_host_operand(entry: &str) -> bool {
    !entry.is_empty()
        && entry.len() <= MAX_TIME_SERVER_LEN
        && entry != NO_TIME_SERVERS
        && entry
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

/// Render a server list as its canonical `,`-joined spelling — the exact
/// form [`parse_time_servers`] round-trips, with the empty list spelled
/// [`NO_TIME_SERVERS`].
fn render_time_servers(servers: &[String]) -> String {
    if servers.is_empty() {
        return String::from(NO_TIME_SERVERS);
    }
    let mut out = String::new();
    for (index, name) in servers.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(name);
    }
    out
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;
    use std::string::String;

    use super::{
        CacheClass, CacheMode, ConfigError, Hostname, Key, LoginType, NetToggle, ParseError,
        RefreshCadence, SocketBudget, Switch, SynCookies, SystemConfig, ValueShape, ZoneName,
        CONFIG_PATH, DEFAULT_CLICK_DEBOUNCE_MS, DEFAULT_ZONE, MAX_CLICK_DEBOUNCE_MS,
        MAX_CONFIG_LEN, MAX_TIME_SERVERS, MAX_TIME_SERVER_LEN, NO_TIME_SERVERS,
    };
    use std::string::ToString;
    use std::vec;
    use std::vec::Vec;
    use tairix_abi::audio::{AudioBaseline, AudioGain, AudioLocation};
    use tairix_abi::driver::gpio::Polarity;
    use tairix_abi::netshare_ipc::DialectFloor;
    use tairix_abi::thermal_ipc::{FanMode, FanPolicy};

    /// The kind of `text`'s refusal, for the tests that assert what was
    /// refused rather than where.
    fn parse_kind(text: &str) -> Result<SystemConfig, ConfigError> {
        SystemConfig::parse(text).map_err(|refused| refused.kind)
    }

    #[test]
    fn a_refusal_names_the_line_that_raised_it() {
        let text = "# header\n\nos.loginType text\ncache.all maybe\n";
        assert_eq!(
            SystemConfig::parse(text),
            Err(ParseError::at(4, ConfigError::InvalidValue))
        );
        assert_eq!(
            SystemConfig::parse("os.loginType text\r\nos.loginType text\r\n"),
            Err(ParseError::at(2, ConfigError::DuplicateKey))
        );
        assert_eq!(
            SystemConfig::parse("os.bogus x\n").map_err(|refused| refused.to_string()),
            Err(String::from("line 1: configuration names an unknown key"))
        );
    }

    #[test]
    fn an_oversized_store_is_refused_as_a_whole() {
        let text = "#".repeat(MAX_CONFIG_LEN + 1);
        assert_eq!(
            SystemConfig::parse(&text),
            Err(ParseError::whole(ConfigError::TooLong))
        );
    }

    #[test]
    fn an_empty_store_is_the_default_configuration() {
        assert_eq!(parse_kind(""), Ok(SystemConfig::default()));
        // A machine that can run a desktop boots to one; login degrades to
        // the text prompt on one that cannot.
        assert_eq!(SystemConfig::default().login_type, LoginType::Graphical);
        assert_eq!(
            SystemConfig::default().render_value(Key::LoginType),
            "graphical"
        );
    }

    #[test]
    fn the_wireless_policy_defaults_to_the_seat_the_world_and_private_addresses() {
        let policy = SystemConfig::default().wireless_policy();
        assert_eq!(policy.control, super::WirelessControl::Seat);
        assert_eq!(policy.country, super::WORLD_ALPHA2);
        assert!(policy.private_address);
        let config = parse_kind(
            "wireless.control admin\nwireless.country GB\n\
             wireless.private-address off\n",
        )
        .expect("parses");
        let policy = config.wireless_policy();
        assert_eq!(policy.control, super::WirelessControl::Admin);
        assert_eq!(policy.country, *b"GB");
        assert!(!policy.private_address);
        assert_eq!(config.render_value(Key::WirelessCountry), "GB");
        assert_eq!(
            parse_kind(&config.render()).map(|again| again.wireless_policy()),
            Ok(policy),
            "the render reads back"
        );
        assert_eq!(
            parse_kind("wireless.country world\n")
                .map(|config| config.render_value(Key::WirelessCountry)),
            Ok(String::from("world"))
        );
    }

    #[test]
    fn a_wireless_policy_outside_its_values_is_refused() {
        for text in [
            "wireless.control anyone\n",
            "wireless.country gb\n",
            "wireless.country GBR\n",
            "wireless.country XX\n",
            "wireless.private-address true\n",
        ] {
            assert_eq!(parse_kind(text), Err(ConfigError::InvalidValue), "{text}");
        }
    }

    #[test]
    fn login_type_parses_both_values() {
        let config = parse_kind("os.loginType graphical\n").expect("parses");
        assert_eq!(config.login_type, LoginType::Graphical);
        let config = parse_kind("os.loginType text\n").expect("parses");
        assert_eq!(config.login_type, LoginType::Text);
    }

    #[test]
    fn comments_blank_lines_and_whitespace_are_tolerated() {
        let text = "\
# a leading comment
\t
   os.loginType    graphical   # boot to the desktop
";
        let config = parse_kind(text).expect("parses");
        assert_eq!(config.login_type, LoginType::Graphical);
    }

    #[test]
    fn unknown_key_fails_closed() {
        assert_eq!(
            parse_kind("os.unknown text\n"),
            Err(ConfigError::UnknownKey),
        );
    }

    #[test]
    fn invalid_value_fails_closed() {
        assert_eq!(
            parse_kind("os.loginType desktop\n"),
            Err(ConfigError::InvalidValue),
        );
        // Values are case-sensitive: one canonical spelling.
        assert_eq!(
            parse_kind("os.loginType Graphical\n"),
            Err(ConfigError::InvalidValue),
        );
    }

    #[test]
    fn missing_value_fails_closed() {
        assert_eq!(parse_kind("os.loginType\n"), Err(ConfigError::MissingValue),);
        assert_eq!(
            parse_kind("os.loginType   # no value\n"),
            Err(ConfigError::MissingValue),
        );
    }

    #[test]
    fn duplicate_key_fails_closed() {
        assert_eq!(
            parse_kind("os.loginType text\nos.loginType graphical\n"),
            Err(ConfigError::DuplicateKey),
        );
    }

    #[test]
    fn an_oversized_store_is_refused_before_scanning() {
        let mut text = String::from("os.loginType text\n");
        while text.len() <= MAX_CONFIG_LEN {
            text.push_str("# padding comment line\n");
        }
        assert_eq!(parse_kind(&text), Err(ConfigError::TooLong));
    }

    #[test]
    fn click_debounce_defaults_to_twenty_five_milliseconds() {
        assert_eq!(
            SystemConfig::default().input_mouse_debounce_ms,
            DEFAULT_CLICK_DEBOUNCE_MS
        );
    }

    #[test]
    fn click_debounce_accepts_a_millisecond_count_and_zero() {
        let config = parse_kind("input.mouse.debounce 40\n").expect("parses");
        assert_eq!(config.input_mouse_debounce_ms, 40);
        // Zero is the documented way to disable the filter for a device whose
        // rapid-fire mode emits deliberate click pairs.
        let off = parse_kind("input.mouse.debounce 0\n").expect("parses");
        assert_eq!(off.input_mouse_debounce_ms, 0);
    }

    #[test]
    fn click_debounce_refuses_a_window_it_will_not_honour() {
        // Refused, not clamped: an operator who asked for a window the system
        // will not apply is told so rather than silently given another.
        for text in [
            "input.mouse.debounce 101\n",
            "input.mouse.debounce -1\n",
            "input.mouse.debounce 25ms\n",
            "input.mouse.debounce lots\n",
        ] {
            assert_eq!(
                parse_kind(text).map(|_| ()),
                Err(ConfigError::InvalidValue),
                "{text:?} must fail closed"
            );
        }
        // A key with no value at all is the line parser's refusal, and its
        // more precise one, before any value spelling is considered.
        assert_eq!(
            parse_kind("input.mouse.debounce \n").map(|_| ()),
            Err(ConfigError::MissingValue)
        );
        assert_eq!(
            parse_kind("input.mouse.debounce 100\n")
                .expect("the bound itself is accepted")
                .input_mouse_debounce_ms,
            MAX_CLICK_DEBOUNCE_MS
        );
    }

    #[test]
    fn an_audio_level_has_one_spelling_and_never_raises() {
        for (spelled, millibel) in [
            ("0dB", 0),
            ("-12dB", -1_200),
            ("-6.5dB", -650),
            ("-6.25dB", -625),
            ("-0.05dB", -5),
            ("-100dB", -10_000),
        ] {
            let mut config = SystemConfig::default();
            assert_eq!(config.set(Key::AudioLevel, spelled), Ok(()), "{spelled}");
            assert_eq!(config.audio_level.millibel(), millibel);
            assert_eq!(config.render_value(Key::AudioLevel), spelled);
        }
        for refused in [
            "",
            "dB",
            "12dB",
            "+1dB",
            "-0dB",
            "-06dB",
            "-6.50dB",
            "-6.255dB",
            "-6.dB",
            "-.5dB",
            "-6",
            "-6 dB",
            "-6db",
            "auto",
            "-99999999999dB",
        ] {
            assert_eq!(
                SystemConfig::default().set(Key::AudioLevel, refused),
                Err(ConfigError::InvalidValue),
                "{refused}"
            );
        }
    }

    #[test]
    fn an_audio_device_preference_is_auto_or_a_location() {
        let mut config = SystemConfig::default();
        assert_eq!(config.render_value(Key::AudioOutput), "auto");
        assert_eq!(config.set(Key::AudioOutput, "9f3a1c0042de7701.0"), Ok(()));
        assert_eq!(
            config.audio_output,
            AudioLocation::new(0x9f3a_1c00_42de_7701, 0).ok()
        );
        assert_eq!(config.render_value(Key::AudioOutput), "9f3a1c0042de7701.0");
        assert_eq!(config.set(Key::AudioInput, "auto"), Ok(()));
        assert_eq!(config.audio_input, None);
        for refused in ["speakers", "9F3A1C0042DE7701.0", "0000000000000000.0", ""] {
            assert_eq!(
                config.set(Key::AudioInput, refused),
                Err(ConfigError::InvalidValue),
                "{refused}"
            );
        }
        assert_eq!(
            config.audio_baseline(),
            AudioBaseline {
                output: config.audio_output,
                input: None,
                level: AudioGain::UNITY,
            }
        );
    }

    #[test]
    fn the_fan_keys_set_one_policy_and_each_refuses_what_its_range_does_not_hold() {
        let config = SystemConfig::parse(
            "cooling.fan.mode auto\ncooling.fan.line 18\ncooling.fan.signal active-low\n\
             cooling.fan.start 60\ncooling.fan.hysteresis 8\n",
        )
        .expect("parses");
        assert_eq!(
            config.cooling_fan,
            FanPolicy::new(FanMode::Automatic, Some(18), Polarity::ActiveLow, 60, 8).unwrap()
        );
        assert_eq!(config.cooling_fan.stop_celsius(), 52);
        assert_eq!(SystemConfig::default().cooling_fan, FanPolicy::default());
        for bad in [
            "cooling.fan.mode automatic",
            "cooling.fan.line 64",
            "cooling.fan.line -1",
            "cooling.fan.line GPIO18",
            "cooling.fan.signal low",
            "cooling.fan.start 39",
            "cooling.fan.start 86",
            "cooling.fan.start 65.5",
            "cooling.fan.hysteresis 1",
            "cooling.fan.hysteresis 21",
        ] {
            assert_eq!(parse_kind(bad), Err(ConfigError::InvalidValue), "{bad}");
        }
        let mut set = SystemConfig::default();
        set.set(Key::CoolingFanLine, "none").unwrap();
        assert_eq!(set.cooling_fan.line(), None);
        set.set(Key::CoolingFanLine, "63").unwrap();
        assert_eq!(set.render_value(Key::CoolingFanLine), "63");
        assert_eq!(
            set.set(Key::CoolingFanStart, "99"),
            Err(ConfigError::InvalidValue)
        );
        assert_eq!(
            set.cooling_fan.start_celsius(),
            65,
            "a refusal changes nothing"
        );
    }

    #[test]
    fn the_host_name_is_a_host_name_and_tairix_by_default() {
        assert_eq!(
            SystemConfig::default().render_value(Key::Hostname),
            "tairix"
        );
        let named = parse_kind("os.hostname Desk-2.example.org\n").expect("a host name");
        assert_eq!(named.hostname.as_str(), "Desk-2.example.org");
        assert_eq!(named.render_value(Key::Hostname), "Desk-2.example.org");
        let mut config = SystemConfig::default();
        let long = "a".repeat(tairix_abi::sysinfo::HOSTNAME_MAX + 1);
        for refused in ["", "-desk", "de_sk", "desk.", "de sk", long.as_str()] {
            assert_eq!(
                config.set(Key::Hostname, refused),
                Err(ConfigError::InvalidValue),
                "{refused:?}"
            );
        }
        assert_eq!(
            config.hostname,
            Hostname::default(),
            "a refusal changes nothing"
        );
        assert!(!Key::Hostname.is_network() && !Key::Hostname.is_audio());
    }

    #[test]
    fn render_parse_round_trips_exactly() {
        for login_type in [LoginType::Text, LoginType::Graphical] {
            for cache_all in [Switch::On, Switch::Off] {
                for cache_filesystem in [CacheMode::Auto, CacheMode::Off] {
                    for net_ipv4_enabled in [NetToggle::Enabled, NetToggle::Disabled] {
                        for syncookies in [SynCookies::Auto, SynCookies::Always] {
                            for net_sockets_mem in
                                [SocketBudget::Auto, SocketBudget::Bytes(64 * 1024 * 1024)]
                            {
                                let keepalive = NetToggle::Enabled;
                                let config = SystemConfig {
                                    login_type,
                                    hostname: Hostname::new("desk.example.org")
                                        .expect("a host name"),
                                    cache_all,
                                    cache_filesystem,
                                    cache_block: CacheMode::Off,
                                    cache_transform: CacheMode::Auto,
                                    cache_semantic: CacheMode::Off,
                                    net_ipv4_enabled,
                                    net_ipv6_enabled: NetToggle::Disabled,
                                    net_ipv6_privacy: NetToggle::Enabled,
                                    net_tcp_syncookies: syncookies,
                                    net_tcp_keepalive: keepalive,
                                    net_tcp_ecn: NetToggle::Enabled,
                                    net_sockets_mem,
                                    wireless_control: super::WirelessControl::Admin,
                                    wireless_country: Some(*b"NZ"),
                                    wireless_private_address: cache_all,
                                    smb_dialect_floor: DialectFloor::Smb302,
                                    time_servers: vec![
                                        String::from("0.example.test"),
                                        String::from("2001:db8::1"),
                                    ],
                                    time_refresh: RefreshCadence::TwoDays,
                                    time_network: cache_all,
                                    time_zone: ZoneName::new("Asia/Kolkata"),
                                    input_mouse_debounce_ms: 40,
                                    audio_output: AudioLocation::new(0x9f3a, 1).ok(),
                                    audio_input: None,
                                    audio_level: AudioGain::new(-650).expect("attenuation"),
                                    cooling_fan: FanPolicy::new(
                                        FanMode::Automatic,
                                        Some(18),
                                        Polarity::ActiveLow,
                                        70,
                                        12,
                                    )
                                    .expect("in range"),
                                };
                                let rendered = config.render();
                                assert_eq!(parse_kind(&rendered), Ok(config));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn net_defaults_match_the_documented_posture() {
        // An absent store: both families on, privacy off, cookies auto.
        let config = SystemConfig::default();
        assert_eq!(config.net_ipv4_enabled, NetToggle::Enabled);
        assert_eq!(config.net_ipv6_enabled, NetToggle::Enabled);
        assert!(config.net_ipv4_enabled.is_enabled());
        assert!(config.net_ipv6_enabled.is_enabled());
        assert_eq!(config.net_ipv6_privacy, NetToggle::Disabled);
        assert!(!config.net_ipv6_privacy.is_enabled());
        assert_eq!(config.net_tcp_syncookies, SynCookies::Auto);
        // Keepalive is off by default (RFC 1122 §4.2.3.6).
        assert_eq!(config.net_tcp_keepalive, NetToggle::Disabled);
        assert!(!config.net_tcp_keepalive.is_enabled());
        // ECN is off by default (RFC 3168): connections are Not-ECT.
        assert_eq!(config.net_tcp_ecn, NetToggle::Disabled);
        assert!(!config.net_tcp_ecn.is_enabled());
    }

    #[test]
    fn net_keys_parse_their_closed_value_sets() {
        let config = parse_kind(
            "net.ipv4.enabled false\n\
             net.ipv6.enabled true\n\
             net.ipv6.privacy true\n\
             net.tcp.syncookies always\n\
             net.tcp.keepalive true\n\
             net.tcp.ecn true\n",
        )
        .expect("parses");
        assert_eq!(config.net_ipv4_enabled, NetToggle::Disabled);
        assert_eq!(config.net_ipv6_enabled, NetToggle::Enabled);
        assert_eq!(config.net_ipv6_privacy, NetToggle::Enabled);
        assert_eq!(config.net_tcp_syncookies, SynCookies::Always);
        assert_eq!(config.net_tcp_keepalive, NetToggle::Enabled);
        assert_eq!(config.net_tcp_ecn, NetToggle::Enabled);
    }

    #[test]
    fn the_smb_floor_is_3_0_unless_raised_and_takes_only_its_spellings() {
        assert_eq!(
            SystemConfig::default().smb_dialect_floor,
            DialectFloor::Smb300
        );
        for floor in DialectFloor::ALL {
            let text = format!("smb.dialect.floor {}\n", floor.as_str());
            assert_eq!(
                parse_kind(&text).map(|config| config.smb_dialect_floor),
                Ok(floor)
            );
        }
        for refused in ["2.1", "3.02", "3.11", "3", "smb3", "3.0.0"] {
            let text = format!("smb.dialect.floor {refused}\n");
            assert_eq!(
                parse_kind(&text),
                Err(ConfigError::InvalidValue),
                "{refused:?}: nothing below 3.0, and one spelling each"
            );
        }
        assert!(
            !Key::SmbDialectFloor.is_network(),
            "the share service's policy, never the stack's"
        );
    }

    #[test]
    fn net_rejects_the_wrong_value_vocabulary() {
        // The family switches take true/false, never the caches' on/off.
        assert_eq!(
            parse_kind("net.ipv4.enabled on\n"),
            Err(ConfigError::InvalidValue),
        );
        // Values are case-sensitive: one canonical spelling.
        assert_eq!(
            parse_kind("net.ipv6.enabled True\n"),
            Err(ConfigError::InvalidValue),
        );
        // SYN-cookies has no `off`: an undefended queue is not a setting.
        assert_eq!(
            parse_kind("net.tcp.syncookies off\n"),
            Err(ConfigError::InvalidValue),
        );
    }

    #[test]
    fn cache_defaults_are_all_enabled() {
        // An absent store reproduces today's behaviour: every cache on.
        let config = SystemConfig::default();
        assert_eq!(config.cache_all, Switch::On);
        for class in CacheClass::ALL {
            assert_eq!(config.effective_cache(*class), CacheMode::Auto);
            assert!(config.effective_cache(*class).admits());
        }
    }

    #[test]
    fn cache_keys_parse_their_closed_value_sets() {
        let config = parse_kind(
            "cache.all off\n\
             cache.filesystem off\n\
             cache.block auto\n\
             cache.transform off\n\
             cache.semantic auto\n",
        )
        .expect("parses");
        assert_eq!(config.cache_all, Switch::Off);
        assert_eq!(config.cache_filesystem, CacheMode::Off);
        assert_eq!(config.cache_block, CacheMode::Auto);
        assert_eq!(config.cache_transform, CacheMode::Off);
        assert_eq!(config.cache_semantic, CacheMode::Auto);
    }

    #[test]
    fn cache_all_off_is_a_ceiling_over_every_class() {
        // Master off disables every class regardless of the per-class value.
        let config = parse_kind("cache.all off\ncache.filesystem auto\n").expect("parses");
        for class in CacheClass::ALL {
            assert_eq!(config.effective_cache(*class), CacheMode::Off);
            assert!(!config.effective_cache(*class).admits());
        }
    }

    #[test]
    fn per_class_off_disables_only_that_class() {
        let config = parse_kind("cache.filesystem off\n").expect("parses");
        assert_eq!(
            config.effective_cache(CacheClass::Filesystem),
            CacheMode::Off
        );
        assert_eq!(config.effective_cache(CacheClass::Block), CacheMode::Auto);
        assert_eq!(
            config.effective_cache(CacheClass::Transform),
            CacheMode::Auto
        );
        assert_eq!(
            config.effective_cache(CacheClass::Semantic),
            CacheMode::Auto
        );
    }

    #[test]
    fn cache_class_maps_to_its_key() {
        for class in CacheClass::ALL {
            // The key a class points at must decode its own per-class value
            // set (`auto`/`off`), never the master's (`on`/`off`).
            assert_eq!(
                class.key().shape(),
                ValueShape::Closed(&["auto", "off"]),
                "{class:?} must decode its own per-class value set"
            );
        }
    }

    #[test]
    fn cache_rejects_the_wrong_value_vocabulary() {
        // The master takes on/off, a per-class takes auto/off; they never mix.
        assert_eq!(
            parse_kind("cache.all auto\n"),
            Err(ConfigError::InvalidValue),
        );
        assert_eq!(
            parse_kind("cache.filesystem on\n"),
            Err(ConfigError::InvalidValue),
        );
    }

    #[test]
    fn the_time_defaults_never_query_a_public_server_uninvited() {
        // TAIRiX has no NTP-pool vendor zone, so an out-of-the-box machine
        // names no server and simply never queries; the operator or the
        // installer configures the list.
        let config = SystemConfig::default();
        assert!(config.time_servers.is_empty());
        assert_eq!(config.render_value(Key::TimeServers), NO_TIME_SERVERS);
        assert_eq!(config.time_refresh, RefreshCadence::Daily);
    }

    #[test]
    fn a_time_server_list_parses_renders_and_round_trips() {
        let config =
            parse_kind("time.servers 0.example.test, 9.9.9.9 ,2001:db8::1\n").expect("parses");
        assert_eq!(
            config.time_servers,
            vec![
                String::from("0.example.test"),
                String::from("9.9.9.9"),
                String::from("2001:db8::1"),
            ]
        );
        assert_eq!(
            config.render_value(Key::TimeServers),
            "0.example.test,9.9.9.9,2001:db8::1"
        );
        // `none` is the empty list's canonical spelling, so the whole
        // registry is always renderable and always re-parseable.
        let empty = parse_kind("time.servers none\n").expect("parses");
        assert!(empty.time_servers.is_empty());
        assert_eq!(parse_kind(&empty.render()), Ok(empty));
    }

    #[test]
    fn a_malformed_time_server_list_fails_closed() {
        for text in [
            // An empty entry, either end or in the middle.
            "time.servers \n",
            "time.servers ,\n",
            "time.servers a.test,,b.test\n",
            "time.servers a.test,\n",
            // A duplicate would waste a rotation slot on one server.
            "time.servers a.test,a.test\n",
            // Bytes no host operand can contain.
            "time.servers a test\n",
            "time.servers a/b.test\n",
            "time.servers a\\b.test\n",
            "time.servers ../../etc\n",
            // `none` is the list's own empty spelling, never a host.
            "time.servers a.test,none\n",
        ] {
            assert!(
                matches!(
                    parse_kind(text),
                    Err(ConfigError::InvalidValue | ConfigError::MissingValue)
                ),
                "{text:?} must be refused"
            );
        }
        // An over-long entry is refused rather than truncated.
        let long = "a".repeat(MAX_TIME_SERVER_LEN + 1);
        assert_eq!(
            parse_kind(&format!("time.servers {long}\n")),
            Err(ConfigError::InvalidValue)
        );
    }

    #[test]
    fn a_list_past_the_engines_reach_is_refused_not_silently_dropped() {
        // A configured server the client could never query would be a lie,
        // so the bound the engine holds is the bound the store enforces.
        let fits: Vec<String> = (0..MAX_TIME_SERVERS)
            .map(|i| format!("s{i}.test"))
            .collect();
        let config = parse_kind(&format!("time.servers {}\n", fits.join(","))).expect("parses");
        assert_eq!(config.time_servers.len(), MAX_TIME_SERVERS);

        let too_many: Vec<String> = (0..=MAX_TIME_SERVERS)
            .map(|i| format!("s{i}.test"))
            .collect();
        assert_eq!(
            parse_kind(&format!("time.servers {}\n", too_many.join(","))),
            Err(ConfigError::TooManyTimeServers)
        );
    }

    #[test]
    fn every_refresh_cadence_parses_and_names_its_span() {
        for cadence in RefreshCadence::ALL {
            let text = format!("time.refresh {}\n", cadence.as_str());
            let config = parse_kind(&text).expect("parses");
            assert_eq!(config.time_refresh, *cadence);
            assert_eq!(config.render_value(Key::TimeRefresh), cadence.as_str());
            // Every cadence is a real, positive span in whole hours.
            assert!(cadence.interval().secs() >= 6 * 3_600);
        }
        assert_eq!(RefreshCadence::Daily.interval().secs(), 86_400);
        // A free-form span is not admitted: the closed set is the politeness
        // control.
        for value in ["1h", "0d", "30s", "1 d", "", "daily"] {
            assert_eq!(RefreshCadence::from_value(value), None, "{value:?}");
        }
        assert_eq!(
            parse_kind("time.refresh 1h\n"),
            Err(ConfigError::InvalidValue)
        );
    }

    #[test]
    fn the_time_keys_are_not_network_policy() {
        // A `time.*` change must not be delivered to the network stack as a
        // stack-wide policy update.
        assert!(!Key::TimeServers.is_network());
        assert!(!Key::TimeRefresh.is_network());
        assert!(!Key::TimeNetwork.is_network());
    }

    #[test]
    fn the_machine_zone_is_the_stores_default_unless_one_is_named() {
        assert_eq!(SystemConfig::default().time_zone, None);
        assert_eq!(
            SystemConfig::default().render_value(Key::TimeZone),
            "default"
        );
        let paris = parse_kind("time.zone Europe/Paris\n").expect("parses");
        assert_eq!(paris.time_zone, ZoneName::new("Europe/Paris"));
        assert_eq!(paris.render_value(Key::TimeZone), "Europe/Paris");
        let mut config = paris;
        assert_eq!(config.set(Key::TimeZone, DEFAULT_ZONE), Ok(()));
        assert_eq!(config.time_zone, None);
        for refused in ["Europe/Lon don", "/London", "Europe//Paris", "Ü"] {
            assert_eq!(
                config.set(Key::TimeZone, refused),
                Err(ConfigError::InvalidValue),
                "{refused}"
            );
        }
        assert!(!Key::TimeZone.is_network());
    }

    #[test]
    fn network_time_is_on_unless_it_is_switched_off() {
        assert_eq!(SystemConfig::default().time_network, Switch::On);
        let off = parse_kind("time.network off\n").expect("parses");
        assert_eq!(off.time_network, Switch::Off);
        assert_eq!(off.render_value(Key::TimeNetwork), "off");
        for value in ["true", "OFF", "no"] {
            assert_eq!(
                parse_kind(&format!("time.network {value}\n")),
                Err(ConfigError::InvalidValue),
                "{value:?}"
            );
        }
    }

    #[test]
    fn render_lists_every_registry_key() {
        let text = SystemConfig::default().render();
        for key in Key::ALL {
            assert!(text.contains(key.name()), "render omits {}", key.name());
        }
    }

    #[test]
    fn key_registry_round_trips_names_and_values() {
        for key in Key::ALL {
            assert_eq!(Key::from_name(key.name()), Some(*key));
            match key.shape() {
                ValueShape::Closed(values) => assert!(!values.is_empty()),
                ValueShape::Free(form) => assert!(!form.is_empty()),
            }
        }
        assert_eq!(
            Key::from_name("os.LoginType"),
            None,
            "keys are case-sensitive"
        );
        assert_eq!(Key::from_name(""), None);
    }

    #[test]
    fn every_value_a_closed_key_lists_is_one_it_takes_and_renders() {
        for key in Key::ALL {
            if let ValueShape::Closed(values) = key.shape() {
                for value in values {
                    let mut config = SystemConfig::default();
                    assert_eq!(config.set(*key, value), Ok(()), "{} = {value}", key.name());
                    assert_eq!(config.render_value(*key), *value, "{}", key.name());
                }
            }
        }
    }

    #[test]
    fn set_and_get_agree_with_the_typed_field() {
        let mut config = SystemConfig::default();
        config
            .set(Key::LoginType, "graphical")
            .expect("value in set");
        assert_eq!(config.login_type, LoginType::Graphical);
        assert_eq!(config.render_value(Key::LoginType), "graphical");
        assert_eq!(
            config.set(Key::LoginType, "bogus"),
            Err(ConfigError::InvalidValue),
        );
        // A refused set leaves the configuration unchanged.
        assert_eq!(config.login_type, LoginType::Graphical);
    }

    #[test]
    fn exactly_the_net_keys_are_the_network_family() {
        // The classifier decides whether a change is delivered to the running
        // network stack, so a key joining the wrong family would either be
        // silently dropped or hand the stack an unrelated edit.
        for key in Key::ALL {
            assert_eq!(
                key.is_network(),
                key.name().starts_with("net."),
                "{}",
                key.name()
            );
        }
    }

    #[test]
    fn the_network_settings_mapping_reads_every_net_key() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let mut config = SystemConfig::default();
        let defaults = config.network_settings(GIB);
        assert!(defaults.ipv4_enabled && defaults.ipv6_enabled);
        assert!(!defaults.syncookies_always);
        assert!(!defaults.ipv6_privacy && !defaults.tcp_keepalive && !defaults.tcp_ecn);
        assert_eq!(defaults.socket_budget_bytes, 128 * 1024 * 1024);

        config.net_ipv4_enabled = NetToggle::Disabled;
        config.net_tcp_syncookies = SynCookies::Always;
        config.net_ipv6_privacy = NetToggle::Enabled;
        config.net_tcp_keepalive = NetToggle::Enabled;
        config.net_tcp_ecn = NetToggle::Enabled;
        config.net_sockets_mem = SocketBudget::Bytes(4 * 1024 * 1024);
        let set = config.network_settings(GIB);
        assert!(!set.ipv4_enabled && set.ipv6_enabled);
        assert!(set.syncookies_always && set.ipv6_privacy);
        assert!(set.tcp_keepalive && set.tcp_ecn);
        assert_eq!(set.socket_budget_bytes, 4 * 1024 * 1024);
    }

    #[test]
    fn the_socket_budget_follows_the_machine_unless_overridden() {
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: u64 = 1024 * 1024;
        let mut config = SystemConfig::default();

        // `auto` tracks the machine: a small board and a large server get
        // different budgets from the same document.
        assert_eq!(
            config.network_settings(256 * MIB).socket_budget_bytes,
            32 * MIB
        );
        assert_eq!(config.network_settings(GIB).socket_budget_bytes, 128 * MIB);
        assert_eq!(
            config.network_settings(512 * GIB).socket_budget_bytes,
            64 * GIB
        );
        // An unread figure is the smallest machine, never nothing.
        assert_eq!(config.network_settings(0).socket_budget_bytes, 32 * MIB);

        // The per-principal figure is a share of whatever the budget came to.
        assert_eq!(
            config.network_settings(GIB).socket_bytes_per_principal(),
            8 * MIB
        );
        assert_eq!(
            config
                .network_settings(512 * GIB)
                .socket_bytes_per_principal(),
            4 * GIB
        );

        // An override outranks the machine, in both directions.
        config.net_sockets_mem = SocketBudget::Bytes(16 * MIB);
        assert_eq!(
            config.network_settings(512 * GIB).socket_budget_bytes,
            16 * MIB
        );
        assert_eq!(
            config
                .network_settings(512 * GIB)
                .socket_bytes_per_principal(),
            MIB
        );
    }

    #[test]
    fn the_socket_budget_value_set_is_closed() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(SocketBudget::from_value("auto"), Some(SocketBudget::Auto));
        assert_eq!(
            SocketBudget::from_value("64M"),
            Some(SocketBudget::Bytes(64 * MIB))
        );
        assert_eq!(
            SocketBudget::from_value("2G"),
            Some(SocketBudget::Bytes(2 * 1024 * MIB))
        );
        assert_eq!(
            SocketBudget::from_value("1048576"),
            Some(SocketBudget::Bytes(MIB))
        );
        // A budget too small to give one connection a usable window is an
        // outage, so it is refused rather than clamped; so is an absurd one.
        assert_eq!(SocketBudget::from_value("0"), None);
        assert_eq!(SocketBudget::from_value("1K"), None);
        assert_eq!(SocketBudget::from_value("2T"), None);
        assert_eq!(SocketBudget::from_value("99999999999999999999"), None);
        // An overflowing multiply is refused, never wrapped.
        assert_eq!(SocketBudget::from_value("18446744073709551615G"), None);
        assert_eq!(SocketBudget::from_value("-1"), None);
        assert_eq!(SocketBudget::from_value("unlimited"), None);
        assert_eq!(SocketBudget::from_value("Auto"), None);
        assert_eq!(SocketBudget::from_value(""), None);
        assert_eq!(SocketBudget::from_value(" 8M"), None);
        assert_eq!(SocketBudget::from_value("M"), None);

        // The document round-trips through the store's own grammar.
        let parsed = parse_kind("net.sockets.mem 64M\n").expect("parses");
        assert_eq!(parsed.net_sockets_mem, SocketBudget::Bytes(64 * MIB));
        assert_eq!(parsed.render_value(Key::NetSocketsMem), "64M");
        assert_eq!(
            SystemConfig::default().render_value(Key::NetSocketsMem),
            "auto"
        );
        assert_eq!(
            parse_kind("net.sockets.mem 0\n"),
            Err(ConfigError::InvalidValue)
        );
    }

    #[test]
    fn path_constants_are_inside_the_settings_subtree() {
        assert!(CONFIG_PATH.starts_with("/System/Settings/"));
    }

    #[test]
    fn error_display_is_stable() {
        assert_eq!(
            format!("{}", ConfigError::UnknownKey),
            "configuration names an unknown key",
        );
    }
}
