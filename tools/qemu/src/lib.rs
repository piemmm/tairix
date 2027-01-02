//! QEMU runner for TAIRiX integration tests.
//!
//! This crate is the single, documented gateway between the host build and a
//! QEMU process used to execute a kernel-mode integration test. It exists
//! because the charter requires that all tests — including the QEMU-based
//! ones from Stage 2 — run under one orchestrator (`cargo xtask test`) with
//! **no retries** and a **strict timeout**.
//!
//! # Contract
//!
//! A *QEMU integration test* is a `no_std`, `no_main` kernel binary built for
//! one of the Tier-1 bare-metal targets. The binary ends QEMU through its
//! architecture's debug-exit channel (`isa-debug-exit` on x86_64, semihosting
//! on aarch64, the `SiFive` Test device on riscv64) with the status its result
//! has on every one of them: [`tairix_arch_api::qemu_exit::PASS_STATUS`] is
//! success, and **only** that. [`Outcome::from_qemu_status`] is the one decoder.
//!
//! # Timeouts and flakiness
//!
//! the charter forbids flaky tests and forbids retries. The runner
//! therefore:
//!
//! * Enforces an *inactivity* deadline supplied by the caller: a guest is
//!   declared hung once it produces no new serial output for the whole
//!   budget. Every line the guest prints resets it, so a guest that is merely
//!   slow (heavily co-scheduled, or on a slow host core) is never killed while
//!   it keeps making progress. That immunity to host load is what lets the
//!   matrix run many guests at once without a slow one degrading into a flaky
//!   timeout. A guest that genuinely falls silent for the budget is
//!   `Outcome::Timeout`, which the runner converts into a failure — never
//!   into a retry.
//! * Enforces an absolute wall-clock ceiling too ([`Spec::runtime_ceiling`]),
//!   because the heartbeat alone cannot bound a guest that keeps *talking*
//!   while making no progress — a service retrying a failed request on a
//!   timer resets the heartbeat forever, and one such guest would otherwise
//!   stall the whole matrix behind it indefinitely. Exceeding it is
//!   `Outcome::RuntimeCeilingExceeded`, reported apart from `Timeout` because
//!   the two describe different faults. A run whose *success* requires long
//!   continuous work — a whole-RAM memtest sweep — declares its own ceiling
//!   ([`Spec::with_runtime_ceiling`]) rather than inheriting the multiple of a
//!   silence budget that describes no part of its work.
//! * Kills (`SIGKILL`) the QEMU child if either deadline is hit so a wedged VM
//!   cannot block subsequent tests.
//! * Inherits QEMU's stdout/stderr through capture so the failure report can
//!   include the full serial log without interleaving with later tests.
//! * Retries interrupted pipe reads, fails immediately on a drain error or
//!   panic, and distinguishes a prematurely closed serial channel from a guest
//!   timeout if QEMU remains running; marker-gated input can therefore never
//!   fail with a misleading diagnosis because the host stopped observing
//!   output.
//!
//! # Per-architecture surface
//!
//! Architecture-specific defaults (RAM size, OVMF/UEFI flags, debug-exit
//! device) and argv assembly live in dedicated modules (`x86_64` today;
//! Stage 3b/3c/3d add `aarch64`, `riscv64`, `wasm32`). The generic types in
//! this file — [`Outcome`], [`Arch`], [`Spec`], [`Runner`] — are
//! architecture-neutral; [`Runner::run`] dispatches into the per-arch module
//! through a single `match` on [`Spec::arch`].

#![forbid(unsafe_code)]
#![deny(missing_docs)]
// The caller may supervise children a panicking print would orphan, so the
// library prints nothing itself: its diagnostics go through `Launch::note`.
#![deny(clippy::print_stderr, clippy::print_stdout, clippy::dbg_macro)]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tairix_arch_api::fatal::{decode_kept, FATAL_RECORDS, KEPT_BYTES, KEPT_SYMBOL};
use tairix_binfmt::elf::{ElfView, SHT_SYMTAB};
use tairix_itest_witness::MESSAGE_SOURCE_SLOT;

pub mod aarch64;
pub mod disk;
pub mod display;
mod qmp;
pub mod riscv64;
pub mod screendump;
mod vnc;
pub mod x86_64;

/// I/O port the QEMU `isa-debug-exit` device listens on for x86_64 tests.
///
/// Re-exported from [`x86_64::ISA_DEBUG_EXIT_IOPORT`] for callers that
/// already depend on the top-level module.
pub const ISA_DEBUG_EXIT_IOPORT: u16 = x86_64::ISA_DEBUG_EXIT_IOPORT;

/// I/O port size the QEMU `isa-debug-exit` device is configured with.
///
/// Re-exported from [`x86_64::ISA_DEBUG_EXIT_IOSIZE`] for callers that
/// already depend on the top-level module.
pub const ISA_DEBUG_EXIT_IOSIZE: u8 = x86_64::ISA_DEBUG_EXIT_IOSIZE;

/// Outcome of running a QEMU integration test.
#[derive(Debug)]
pub enum Outcome {
    /// The kernel reported success ([`Outcome::from_qemu_status`]).
    ///
    /// A pass carries its transcript like every other outcome: the guest
    /// exiting successfully is not the end of a run's verification — a
    /// screendump the caller asserts afterwards can still fail, and
    /// discarding the transcript on the way there leaves that failure with
    /// no evidence to explain it.
    Pass {
        /// Captured QEMU stdout for the whole run.
        serial: String,
    },
    /// The kernel signalled a non-success value, or QEMU exited with an
    /// unexpected status. `serial` holds the captured QEMU stdout for the
    /// failure report.
    Fail {
        /// QEMU exit status, as returned by the OS.
        status: i32,
        /// Captured QEMU stdout (serial-over-stdio), best-effort.
        serial: String,
    },
    /// The guest produced no new serial output for the whole inactivity
    /// budget before exiting; it was treated as hung and QEMU was killed.
    Timeout {
        /// No-progress (inactivity) budget the test was given: the longest
        /// the guest may fall silent before it is declared hung.
        budget: Duration,
        /// Captured QEMU stdout up to the kill, best-effort.
        serial: String,
        /// The guest's CPUs, read off the QEMU monitor at the moment the
        /// guest was declared hung.
        cpu_state: CpuState,
    },
    /// The run reached its absolute wall-clock ceiling
    /// ([`Spec::runtime_ceiling`]) while the guest was still alive and had
    /// not been silent long enough to be declared hung.
    ///
    /// This is the bound that catches a guest which keeps *talking* but never
    /// finishes — a service retrying a failed request on a timer, a
    /// choreography waiting on a witness that will never arrive, or a gated
    /// run whose out-of-guest observer never confirmed the round trip. The
    /// inactivity heartbeat can never fire for such a guest, so without this
    /// ceiling the run would never end.
    ///
    /// Reported separately from [`Self::Timeout`] because the two say
    /// different things about the guest, and conflating them costs a
    /// diagnosis: a hung guest stopped talking, whereas this guest was
    /// running and simply never completed. `silent_for` is how long it had
    /// produced no serial output when it was killed, which is the number that
    /// tells the two apart on sight — a value near zero means a live guest
    /// that kept working and never completed, while a value approaching
    /// `ceiling` means it went quiet early and stalled at a fixed point.
    RuntimeCeilingExceeded {
        /// Absolute wall-clock ceiling the run was given.
        ceiling: Duration,
        /// How long the guest had produced no serial output at the kill.
        silent_for: Duration,
        /// Captured QEMU stdout up to the kill, best-effort.
        serial: String,
        /// The guest's CPUs, read off the QEMU monitor at the moment the run
        /// was killed.
        cpu_state: CpuState,
    },
    /// The guest's kernel wrote the record a fatal report ends with
    /// ([`tairix_arch_api::fatal`]), and the run was ended at that instant: a
    /// kernel that has written it has stopped for good, so waiting out the
    /// inactivity budget would only delay the verdict.
    Fatal {
        /// The record, the one line naming the cause.
        record: String,
        /// Captured QEMU stdout up to the kill, best-effort.
        serial: String,
        /// The guest's CPUs, read off the QEMU monitor as the record arrived:
        /// the stacks still hold the frames that reached the report, which the
        /// record cannot carry.
        cpu_state: CpuState,
    },
}

/// What a stopped guest's QEMU monitor said of its CPUs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CpuState {
    /// Each vCPU's register file, the cause the kernel's fatal latch kept,
    /// and the kernel text named anywhere in the report: short enough to show
    /// in a failure message.
    pub summary: String,
    /// Each core's stack, and the one a fatal record says the failing code
    /// ran on: the bulk, kept beside the transcript.
    pub stacks: String,
}

impl CpuState {
    /// No state, for the reason given.
    fn unavailable(reason: String) -> Self {
        Self {
            summary: reason,
            stacks: String::new(),
        }
    }
}

impl fmt::Display for CpuState {
    /// The whole report: the summary, then the stacks.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary)?;
        f.write_str(&self.stacks)
    }
}

/// How a run that did not pass ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Failure<'o> {
    /// In a line.
    pub how: String,
    /// What the guest's CPUs were doing, where they were read, and when.
    pub state: Option<(&'static str, &'o CpuState)>,
}

/// When a guest's CPUs are read as its run is given up on.
const AT_THE_KILL: &str = "at the kill";

impl Outcome {
    /// Decode the status QEMU exited with: a [`Outcome::Pass`] only for
    /// [`PASS_STATUS`](tairix_arch_api::qemu_exit::PASS_STATUS), which nothing
    /// but a guest reporting success ends QEMU with.
    #[must_use]
    pub fn from_qemu_status(status: i32, serial: String) -> Self {
        if status == i32::from(tairix_arch_api::qemu_exit::PASS_STATUS) {
            Outcome::Pass { serial }
        } else {
            Outcome::Fail { status, serial }
        }
    }

    /// Returns `true` only for `Outcome::Pass`. Convenience for runners that
    /// turn the outcome into a process exit code.
    #[must_use]
    pub fn is_pass(&self) -> bool {
        matches!(self, Outcome::Pass { .. })
    }

    /// How a run that did not pass ended, or `None` for one that did.
    #[must_use]
    pub fn failure(&self) -> Option<Failure<'_>> {
        let (how, state) = match self {
            Outcome::Pass { .. } => return None,
            Outcome::Fail { status, .. } => (format!("FAILED: qemu status {status}"), None),
            Outcome::Timeout {
                budget, cpu_state, ..
            } => (
                format!(
                    "HUNG: the guest fell silent for its whole {budget:?} inactivity budget; the \
                     transcript's last line is the stall point"
                ),
                Some((AT_THE_KILL, cpu_state)),
            ),
            // The silence at the kill is the first thing a reader needs: near
            // zero, the guest was alive and never finished; close to the
            // ceiling, it stalled early and the transcript ends where.
            Outcome::RuntimeCeilingExceeded {
                ceiling,
                silent_for,
                cpu_state,
                ..
            } => (
                format!(
                    "UNFINISHED at the {ceiling:?} runtime ceiling: the guest was still alive and \
                     never completed; silent for {silent_for:?} at the kill"
                ),
                Some((AT_THE_KILL, cpu_state)),
            ),
            Outcome::Fatal {
                record, cpu_state, ..
            } => (
                format!("FATAL: the guest's kernel stopped: {record}"),
                Some(("at the record", cpu_state)),
            ),
        };
        Some(Failure { how, state })
    }

    /// The run's captured transcript, whichever outcome it reached.
    ///
    /// Every variant carries one, so a caller that persists the transcript
    /// as evidence does it once for the run rather than once per verdict —
    /// including for a pass, which is the outcome whose evidence a reader is
    /// most likely to want and least likely to have.
    #[must_use]
    pub fn serial(&self) -> &str {
        match self {
            Outcome::Pass { serial }
            | Outcome::Fail { serial, .. }
            | Outcome::Timeout { serial, .. }
            | Outcome::RuntimeCeilingExceeded { serial, .. }
            | Outcome::Fatal { serial, .. } => serial,
        }
    }
}

/// A backing block device attached to the guest.
///
/// The attachment is a raw image surfaced to the guest as a modern
/// virtio block device: a `virtio-blk-pci` function on x86_64 (driven by
/// the Stage 4.D `PciTransport`) or a `virtio-blk-device` on the riscv64
/// `virt` board's virtio-mmio bus (driven by `MmioTransport`). The host
/// prepares the image with [`disk::plant_raw_disk`]; this type only
/// records where it lives so the per-arch argv builder can attach it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockDevice {
    /// Path to the raw backing image on the host.
    pub image: PathBuf,
}

/// A USB mass-storage stick a run plugs in ([`usb_stick_args`]): the raw disk
/// image it holds, writable, and the serial number its device reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsbStick {
    /// Path to the raw disk image on the host.
    pub image: PathBuf,
    /// The serial number the stick's device reports: letters and digits,
    /// which QEMU's option grammar takes as written.
    pub serial: &'static str,
}

/// How a guest NIC's frames leave the machine.
///
/// Both backends work with no host privileges and no host network setup,
/// so neither a test nor a developer session depends on a `tap` interface
/// or a bridge existing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NetBackend {
    /// A private unix-datagram wire to the harness-side link peer. QEMU
    /// binds `qemu_sock` and sends every guest frame as one raw Ethernet
    /// datagram to `peer_sock`, which the harness binds and answers on.
    /// Each concurrent run gets its own wire, so runs share no port space
    /// and cannot collide.
    Dgram {
        /// Unix datagram socket path QEMU binds (the guest end of the wire).
        qemu_sock: PathBuf,
        /// Unix datagram socket path the harness binds (the peer end); QEMU
        /// sends every guest frame here.
        peer_sock: PathBuf,
    },
    /// QEMU's built-in user-mode network: a DHCP server, a DNS forwarder,
    /// and NAT out through the host's own routing, all inside the QEMU
    /// process. This is what an interactive session needs — a human's guest
    /// must reach a network that answers, and no harness peer is running to
    /// be one.
    User,
}

/// A virtio network interface attached to the guest.
///
/// The attachment is a modern virtio-net device — a `virtio-net-pci`
/// function on x86_64 (driven by the Stage 4.D `PciTransport`) or a
/// `virtio-net-device` on the aarch64/riscv64 `virt` boards' virtio-mmio
/// bus (driven by `MmioTransport`) — over one of the two [`NetBackend`]s.
///
/// When [`NetDevice::pcap`] is set the runner attaches a
/// `filter-dump` that writes every frame on the interface to that host
/// path in `pcap` format, so the host harness can verify the on-wire
/// exchange after the run without linking a packet-capture library into
/// the guest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetDevice {
    /// What the interface's frames are carried over.
    pub backend: NetBackend,
    /// Optional host path for a `pcap` capture of all traffic on this
    /// interface. `None` attaches no capture.
    pub pcap: Option<PathBuf>,
    /// Optional fixed MAC address for the device (`"aa:bb:cc:dd:ee:ff"`).
    /// `None` lets QEMU assign its default. A guest that derives its IPv6
    /// link-local address from the device MAC (EUI-64), or whose
    /// `network.conf` binds the interface by `match.mac`, needs this pinned
    /// so the identity is known ahead of the run.
    pub mac: Option<String>,
}

/// Render the `-netdev …` argument for net device `i` — the one definition
/// every per-arch argv builder shares, so the backend wiring can never
/// drift between transports.
pub(crate) fn netdev_arg(i: usize, dev: &NetDevice) -> OsString {
    match &dev.backend {
        NetBackend::Dgram {
            qemu_sock,
            peer_sock,
        } => {
            let mut arg = OsString::from(format!("dgram,id=net{i},local.type=unix,local.path="));
            arg.push(qemu_sock.as_os_str());
            arg.push(",remote.type=unix,remote.path=");
            arg.push(peer_sock.as_os_str());
            arg
        }
        // Both families are named, and naming *both* is the point: QEMU
        // defaults them on only while neither is mentioned, so `ipv6=on`
        // alone silently turns IPv4 off — the guest then leases nothing and
        // the server never says why, while its SLAAC address comes up
        // normally. Spelling both out states what the session needs and
        // cannot be flipped by a future default.
        NetBackend::User => OsString::from(format!("user,id=net{i},ipv4=on,ipv6=on")),
    }
}

/// Render a `-device <driver>,netdev=net{i}[,mac=…][,<extra>]` argument —
/// the one definition every per-arch argv builder shares, so the device
/// MAC (from which a guest may derive its EUI-64 link-local address) is
/// pinned identically across transports (`virtio-net-device` on the mmio
/// boards, `virtio-net-pci` on x86_64).
pub(crate) fn net_device_arg(driver: &str, i: usize, dev: &NetDevice, extra: &str) -> OsString {
    let mut arg = format!("{driver},netdev=net{i}");
    if let Some(mac) = &dev.mac {
        arg.push_str(",mac=");
        arg.push_str(mac);
    }
    arg.push_str(extra);
    OsString::from(arg)
}

/// Render `["-rtc", "base=<datetime>"]` for a spec that pinned its clock
/// chip's start instant, or nothing for one that left the host clock.
///
/// The one definition every per-arch argv builder shares, so the three
/// boards' emulated RTCs cannot drift on how the instant is spelled. The
/// datetime is UTC — QEMU reads a bare `YYYY-MM-DDTHH:MM:SS` operand as
/// such — and is decomposed through the workspace's one calendar.
pub(crate) fn rtc_base_args(spec: &Spec) -> Option<[OsString; 2]> {
    let secs = spec.rtc_base_unix_secs?;
    let t = tairix_abi::time::CivilTime::from_unix_secs(secs);
    Some([
        OsString::from("-rtc"),
        OsString::from(format!(
            "base={:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        )),
    ])
}

/// A deterministic key-injection request for an input vertical.
///
/// A `no_std`, non-interactive QEMU guest cannot type at itself, and the
/// runner's stdin is `null` (no interactivity). To make
/// a real device→driver input event deterministic, the runner attaches a
/// `virtio-keyboard-device` and a QEMU monitor over a private unix
/// socket, waits for the guest to print [`ready_marker`](Self::ready_marker)
/// on the serial console (proving the driver has the event queue armed),
/// then sends one `sendkey` through the monitor. QEMU emits a real
/// press+release event pair to the guest — the virtio-input analogue of
/// the PS/2 vertical's `0xD2` output-buffer injection, with the event
/// originating device-side rather than guest-side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyInjection {
    /// Serial-console substring the runner waits for before injecting.
    /// The guest prints it once its virtio-input event queue is armed.
    pub ready_marker: String,
    /// QEMU `QKeyCode` name to send (e.g. `"a"`). QEMU translates it to
    /// the guest-visible evdev keycode the driver decodes.
    pub key: String,
    /// How many times [`ready_marker`](Self::ready_marker) must appear
    /// before the key is sent (minimum 1). With a pointer sibling
    /// attached ([`Spec::with_virtio_mouse`]) the guest arms one driver
    /// instance per virtio-input node and prints the marker once per
    /// instance; injecting on the first sighting could race the
    /// keyboard's own arming (the first-armed instance may be the
    /// mouse's), losing the keypress against an un-ready device.
    pub ready_occurrences: u32,
}

/// A deterministic typed-text injection request for an interactive
/// vertical whose console input is the seat keyboard, not the serial line
/// — the multi-key sibling of [`KeyInjection`].
///
/// With a display attached the guest's primary console takes input only
/// from its own keyboard, so a dialogue (a passphrase, a login) cannot be
/// scripted over serial. The runner instead attaches a
/// `virtio-keyboard-device`, waits for [`ready_marker`](Self::ready_marker)
/// on the serial console (proving the keyboard driver is armed — typed
/// keys buffer as type-ahead until the guest's reader drains them), then
/// presses its [`keys`](Self::keys) one `sendkey` at a time through the QEMU
/// monitor. Keys are **paced**: each is held briefly and the next is sent
/// only after the previous hold has elapsed, so repeated characters
/// ("tt") arrive as distinct press/release edges and are never coalesced
/// by the device (deterministic, not timing-lucky).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyTyping {
    /// Serial-console substring the runner waits for before typing.
    pub ready_marker: String,
    /// How many times [`ready_marker`](Self::ready_marker) must appear
    /// before typing starts (minimum 1) — the same per-driver-instance
    /// counting as [`KeyInjection::ready_occurrences`].
    pub ready_occurrences: u32,
    /// What the step presses.
    pub keys: TypedKeys,
}

/// What one [`KeyTyping`] step presses, one key at a time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TypedKeys {
    /// Text, character by character: printable ASCII, `\n` (sent as `ret`),
    /// `\t` (sent as `tab`), or the `\u{3}` Ctrl-C chord. The runner fails
    /// the run on the first untypable character (fail closed, never skipped).
    Text(String),
    /// Keys no character reaches.
    Named(Vec<NamedKey>),
}

/// A key no character reaches, which a [`TypedKeys::Named`] step presses.
///
/// A closed set, so a script cannot name a key the monitor would ignore and
/// learn of it only when the step is reached, after the guest has booted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamedKey {
    /// Escape.
    Escape,
    /// F11.
    F11,
    /// `Meta+Shift+3`, the desktop's chord for a still of the screen: pressed
    /// together, as the chord is.
    CaptureScreen,
    /// `Meta+Shift+5`, the desktop's chord for its capture bar.
    CaptureBar,
    /// The right arrow.
    Right,
    /// Return.
    Enter,
}

impl NamedKey {
    /// The name QEMU's `sendkey` knows the key, or the chord, by.
    #[must_use]
    pub const fn qemu_name(self) -> &'static str {
        match self {
            Self::Escape => "esc",
            Self::F11 => "f11",
            Self::CaptureScreen => "meta_l-shift-3",
            Self::CaptureBar => "meta_l-shift-5",
            Self::Right => "right",
            Self::Enter => "ret",
        }
    }
}

impl TypedKeys {
    /// How many keys the step presses.
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.chars().count(),
            Self::Named(keys) => keys.len(),
        }
    }

    /// The QEMU key name of the step's `index`th key, `None` past its end,
    /// or why the key cannot be sent.
    fn key(&self, index: usize) -> Option<Result<String, String>> {
        match self {
            Self::Text(text) => text.chars().nth(index).map(qkeycode_for),
            Self::Named(keys) => keys.get(index).map(|key| Ok(key.qemu_name().to_owned())),
        }
    }
}

/// One step of a deterministic, ordered pointer-injection script — the
/// mouse analogue of [`KeyTyping`].
///
/// Steps run strictly in order, at most one per poll tick: a step fires
/// only after every earlier step has been sent, its own
/// [`ready_marker`](Self::ready_marker) has appeared the required number
/// of times on the serial console, and no earlier-requested screendump is
/// pending unverified (so a dump of the frame *before* a click can never
/// race the click). QEMU delivers each mouse action to the attached
/// `virtio-mouse-device` in send order (`EV_REL` motions and `EV_KEY`
/// button edges share the device's one event queue), so the guest decodes
/// a real device-originated stream in the scripted order; a
/// [`Tap`](PointerAction::Tap) reaches the touchscreen instead. The builder
/// attaches whichever devices the steps name.
///
/// Each device has its own driver, so the guest orders the mouse's events
/// and the touchscreen's only among themselves: a script that moves from one
/// device to the other gates that step on a guest witness that the earlier
/// device's input took effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PointerStep {
    /// Serial-console substring the runner waits for before this step —
    /// a guest-emitted witness proving the state the step targets (a
    /// presented frame, an opened menu) is really established.
    pub ready_marker: String,
    /// How many times [`ready_marker`](Self::ready_marker) must appear
    /// before the step fires (minimum 1).
    pub ready_occurrences: u32,
    /// The pointer action this step injects.
    pub action: PointerAction,
}

/// The pointer action one [`PointerStep`] injects through the QEMU
/// monitor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerAction {
    /// One relative motion: `mouse_move <dx> <dy>` (device counts,
    /// positive rightward/downward).
    Move {
        /// Relative x motion in device counts (positive rightward).
        dx: i32,
        /// Relative y motion in device counts (positive downward).
        dy: i32,
    },
    /// Press the button (its bit joins the tracked button-state mask the
    /// monitor `mouse_button` command sets).
    Press(MouseButton),
    /// Release the button (its bit leaves the tracked mask).
    Release(MouseButton),
    /// Press *and* release the button, as one step.
    ///
    /// A click is one gesture, and this is how a script says so. Scripting it
    /// as a [`Press`](Self::Press) step followed by a
    /// [`Release`](Self::Release) step splits it across two poll ticks, which
    /// opens a window a guest can exit inside: a desktop acts on the press, so
    /// a guest whose PASS witness is that press's own effect races the release
    /// it has not been sent yet — and a witness that lands first fails the run
    /// for an incomplete script. Sending both mask changes in one tick closes
    /// that window without coalescing anything: the device still sees two
    /// distinct `mouse_button` events, in order.
    ///
    /// [`Press`](Self::Press) and [`Release`](Self::Release) remain for a
    /// gesture whose *duration* is the point — a tap-or-hold, a drag — where
    /// the steps between them are exactly what the script is expressing.
    Click(MouseButton),
    /// Turn the wheel one detent: `mouse_move 0 0 <dz>`. QEMU's HMP
    /// `mouse_move` turns the wheel one detent for any non-zero `dz` whatever
    /// its magnitude, so a step is exactly one detent and a longer turn is
    /// that many steps.
    Wheel(WheelTurn),
    /// Touch the touchscreen at (`x`, `y`) and lift, as one step for the
    /// reason a [`Click`](Self::Click) is one. Sent over the QMP control
    /// monitor, the only one that can place a contact.
    Tap {
        /// Across the screen, `0..=TOUCH_AXIS_MAX` ([`touch_axis`]).
        x: u32,
        /// Down the screen, `0..=TOUCH_AXIS_MAX` ([`touch_axis`]).
        y: u32,
    },
}

/// The touchscreen's far edge on either axis: QEMU reports contacts over
/// `0..=INPUT_EVENT_ABS_MAX` whatever the display's size.
pub const TOUCH_AXIS_MAX: u32 = 0x7FFF;

/// The touch coordinate nearest `pixel` on a screen axis `extent` pixels
/// long; a pixel past the axis is its last.
#[must_use]
pub fn touch_axis(pixel: u32, extent: u32) -> u32 {
    let last = u64::from(extent.saturating_sub(1));
    if last == 0 {
        return 0;
    }
    let pixel = u64::from(pixel).min(last);
    u32::try_from((pixel * u64::from(TOUCH_AXIS_MAX) + last / 2) / last).unwrap_or(TOUCH_AXIS_MAX)
}

/// Which way a [`PointerAction::Wheel`] step turns the wheel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WheelTurn {
    /// Away from the user: `dz` positive, QEMU's `INPUT_BUTTON_WHEEL_UP`,
    /// which scrolls toward the start.
    Away,
    /// Toward the user: `dz` negative, `INPUT_BUTTON_WHEEL_DOWN`, which
    /// scrolls toward the end.
    Toward,
}

impl WheelTurn {
    /// The `dz` argument of the `mouse_move` that turns it.
    #[must_use]
    pub const fn dz(self) -> i32 {
        match self {
            Self::Away => 1,
            Self::Toward => -1,
        }
    }
}

/// A pointer button a [`PointerAction`] presses or releases, named by
/// role exactly as the guest's closed pointer-button set is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    /// The primary (left) button.
    Primary,
    /// The middle button.
    Middle,
    /// The secondary (right) button.
    Secondary,
}

impl MouseButton {
    /// The button's bit in the HMP `mouse_button` state mask, **as QEMU
    /// actually delivers it**: bit `0x1` = left,
    /// `0x2` = right, `0x4` = middle.
    ///
    /// The `qemu-system-*` `mouse_button` help string ("1=L, 2=M, 4=R") is
    /// wrong: QEMU delivers state bit `0x2` as the right button and `0x4` as
    /// the middle one (the `MOUSE_EVENT_*` bits of its `include/ui/console.h`),
    /// the opposite of what the help string claims. Following the help
    /// string sent the secondary press as bit `0x4`, which QEMU delivered
    /// to the guest as a *middle*-button event — so a scripted right-click
    /// never reached the emulated virtio-mouse as a right-click at all.
    const fn mask_bit(self) -> u32 {
        match self {
            MouseButton::Primary => 0x1,
            MouseButton::Secondary => 0x2,
            MouseButton::Middle => 0x4,
        }
    }
}

/// A deterministic, marker-gated screendump request — the host-side
/// scan-out readback of a display vertical. Multiple requests run
/// strictly in declaration order.
///
/// A guest cannot observe its own scan-out after a present (the frame
/// left its address space), so the *host* takes the evidence: once
/// [`ready_marker`](Self::ready_marker) has appeared the runner writes the
/// current display surface to a binary PPM ([`screendump::parse_ppm`]): by one
/// `screendump <path>` through the QEMU monitor, or read over VNC where
/// OpenGL draws the screen, which the monitor finds no surface of. The dump
/// is then read back and fully parsed before the next dump — or any
/// still-unsent pointer step — is allowed to fire, so a PASS chain that
/// ends on a pointer witness cannot outrun the dump and the file can
/// never be truncated by the guest exiting first. The caller asserts the
/// decoded pixels after the run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Screendump {
    /// Serial-console substring the runner waits for before dumping —
    /// typically the guest's own witness that the frame of interest
    /// reached the scan-out surface.
    pub ready_marker: String,
    /// How many times [`ready_marker`](Self::ready_marker) must appear
    /// before the dump is taken (minimum 1).
    pub ready_occurrences: u32,
    /// Host path the PPM image is written to (by QEMU) and read back
    /// from (by the runner and the asserting caller).
    pub path: PathBuf,
}

/// A deterministic, marker-gated raw QEMU-monitor command.
///
/// The generic sibling of [`Screendump`] and [`KeyInjection`]: once
/// [`ready_marker`](Self::ready_marker) has appeared the required number of
/// times on the serial console, the runner sends [`command`](Self::command)
/// verbatim over the QEMU human monitor exactly once. It exists for
/// deterministic device-state changes a guest cannot make itself — the bond
/// failover vertical uses `set_link net0 off` to drop the active member's
/// carrier mid-flow (QEMU raises the guest's virtio config-change interrupt,
/// the driver reports the link down, the bond fails over). Commands run
/// strictly in declaration order, each once its own marker is seen; a run
/// that exits before every command was sent fails the run, so an unreached
/// marker is a test failure, never a silent skip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorCommand {
    /// Serial-console substring the runner waits for before sending.
    pub ready_marker: String,
    /// How many times [`ready_marker`](Self::ready_marker) must appear
    /// before the command is sent (minimum 1).
    pub ready_occurrences: u32,
    /// The human-monitor command line to send (no trailing newline; the
    /// runner appends it).
    pub command: String,
}

/// One step of a deterministic serial-input script for an interactive
/// vertical.
///
/// The guest's `-serial stdio` console is fed from the runner's stdin,
/// but a `no_std`, non-interactive guest cannot type at itself and the
/// runner is non-interactive. To make a real UART
/// RX→`stream_read` exchange deterministic, the runner pipes QEMU's
/// stdin and replays the steps of [`Spec::serial_input`] strictly in
/// order: each step waits for the guest to print
/// [`ready_marker`](Self::ready_marker) on the serial console *after*
/// the previous step's match (proving the reader is blocked on input —
/// e.g. a login prompt), waits [`delay_after_marker`](Self::delay_after_marker),
/// then writes [`line`](Self::line) to the pipe.
/// QEMU delivers the bytes to the guest's serial device RX exactly as a
/// human typing would — one paced byte per supervision tick, the
/// serial-console analogue of [`KeyInjection`].
/// Because matching advances through the log, a repeated prompt (a
/// second `Username: ` after a refused login) anchors its own step. A
/// run that exits before every step was sent fails: an unreached marker
/// means the guest never made the expected exchange.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialInjection {
    /// Serial-console substring the runner waits for before writing.
    /// The guest prints it once it is blocked reading input.
    pub ready_marker: String,
    /// Whether the marker is a one-shot witness — a record a run emits once —
    /// looked for over the whole transcript rather than past the previous
    /// step's match, so one that landed before that match still opens its
    /// step.
    pub witness: bool,
    /// Delay between observing the readiness marker and writing the line.
    /// Zero sends on the same supervision tick.
    pub delay_after_marker: Duration,
    /// Bytes typed in order to the guest's serial input (include the
    /// terminating `\n` for line-oriented readers).
    pub line: String,
}

/// Tier-1 architecture this runner can target.
///
/// `X86_64` and `Riscv64` ship today; Stage 3b/3d add the remaining
/// Tier-1 targets behind their own per-arch modules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arch {
    /// `qemu-system-x86_64`, UEFI boot via OVMF, `isa-debug-exit` on port
    /// `0xf4`. See the [`x86_64`] module for the full argv contract.
    X86_64,
    /// `qemu-system-riscv64`, `OpenSBI` boot on the `virt` board, result
    /// reported through the `SiFive` Test device. See the [`riscv64`]
    /// module for the full argv contract.
    Riscv64,
    /// `qemu-system-aarch64`, `-kernel` boot on the `virt` board, result
    /// reported through ARM semihosting (`SYS_EXIT`). See the
    /// [`aarch64`] module for the full argv contract.
    Aarch64,
}

impl Arch {
    /// Name of the QEMU system binary for this architecture.
    #[must_use]
    pub fn qemu_binary(self) -> &'static str {
        match self {
            Arch::X86_64 => x86_64::QEMU_BINARY,
            Arch::Riscv64 => riscv64::QEMU_BINARY,
            Arch::Aarch64 => aarch64::QEMU_BINARY,
        }
    }
}

/// The emulated sound card a capture records what it received from.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SoundCard {
    /// A virtio sound device on the port's own transport.
    #[default]
    Virtio,
    /// QEMU's USB Audio Class 1.0 speaker (`usb-audio`) behind a `qemu-xhci`
    /// controller.
    Usb,
    /// QEMU's Intel High Definition Audio controller (`intel-hda`) with an
    /// output-only codec (`hda-output`). The codec's timer refills a buffer of
    /// [`HDA_CODEC_BUFFER_BYTES`] from the guest by the virtual clock, and when
    /// a stall of QEMU's main loop lets it fill before the backend drains it,
    /// QEMU discards the whole buffer and traces `hda_audio_overrun`: the run
    /// logs that trace to [`hda_overrun_log`] so a capture is checked against
    /// what the card itself reports losing.
    Hda,
}

/// Bytes `hda-output` holds between the guest's stream and the backend: the
/// whole of it is what one `hda_audio_overrun` discards.
pub const HDA_CODEC_BUFFER_BYTES: usize = 8192;

/// Where an HDA run whose capture is `wav` logs QEMU's overrun trace.
#[must_use]
pub fn hda_overrun_log(wav: &Path) -> PathBuf {
    let mut log = wav.as_os_str().to_owned();
    log.push(".overruns");
    PathBuf::from(log)
}

/// The rate QEMU's `wav` backend states in its header when it may not be
/// told one: its own default.
const WAV_DEFAULT_HZ: u32 = 44_100;

impl SoundCard {
    /// The rate the card's capture header states. The USB card records with
    /// the mixing engine off, where QEMU refuses a stated rate and labels the
    /// device's unconverted stream with its default.
    #[must_use]
    pub const fn capture_label_hz(self) -> u32 {
        match self {
            Self::Virtio | Self::Hda => tairix_test_audio_wire::RATE_HZ,
            Self::Usb => WAV_DEFAULT_HZ,
        }
    }
}

/// The `-audiodev`/`-device` arguments that attach the spec's sound card
/// behind QEMU's `wav` backend, or nothing when the run asked for no capture.
///
/// A capturing machine is clocked by its instructions (`-icount`). A card and
/// its controller consume on QEMU's virtual clock, which otherwise follows the
/// host's: a host that starves the guest of its CPU then runs the card dry
/// while the guest cannot refill it, and the capture records a host's
/// slowness as the guest's lost frames. Counted instructions stop the card
/// whenever the guest stops. The rate is fixed, one instruction a
/// nanosecond, because `shift=auto` rescales instructions to keep pace with
/// the host's clock, which is the coupling this removes. Idle time still
/// passes at the host's pace, so a serial script's typing reaches a guest
/// that is waiting for it.
///
/// One definition for all three ports: the backend's rate, channel count and
/// sample format are the vertical's own, so the recording needs no conversion
/// to be compared sample for sample, and `device` names the per-bus flavour
/// (`virtio-sound-device` on a `virt` board's MMIO transport,
/// `virtio-sound-pci` on x86_64).
///
/// The device presents exactly **one** stream, and that is the backend's own
/// limit rather than a choice: `wav` records what the guest plays and cannot
/// supply capture, so a device declaring a capture stream would be
/// advertising a capability the host has not got (QEMU says so, on stderr,
/// every run).
///
/// The channel maps and jack are asked for because QEMU *advertises* both
/// counts in its configuration space and then answers `NOT_SUPP` to both
/// query classes — it implements neither. They therefore exercise the
/// driver's tolerance of a device that will not describe itself, which is
/// the behaviour of the one sound card this vertical can actually run.
///
/// The USB card records with QEMU's mixing engine off: `usb-audio` applies
/// its emulated volume — 240 of 255 at its own 0 dB — in that engine, so the
/// capture would be the device's analogue stage rather than the samples the
/// bus delivered. With the engine off the file carries the device's own
/// stream unconverted, under a header rate QEMU will not let be stated
/// ([`SoundCard::capture_label_hz`]).
#[must_use]
pub fn audio_wav_args(spec: &Spec, device: &str) -> Vec<OsString> {
    let Some(path) = spec.audio_wav_path.as_ref() else {
        return Vec::new();
    };
    let mut backend = OsString::from("wav,id=snd0,path=");
    backend.push(path.as_os_str());
    let geometry = format!(
        ",out.frequency={},out.channels={},out.format=s16",
        tairix_test_audio_wire::RATE_HZ,
        tairix_test_audio_wire::CHANNELS
    );
    let mut args = match spec.sound_card {
        SoundCard::Virtio => {
            backend.push(geometry);
            vec![
                OsString::from("-audiodev"),
                backend,
                OsString::from("-device"),
                OsString::from(format!("{device},audiodev=snd0,streams=1,chmaps=2,jacks=1")),
            ]
        }
        SoundCard::Hda => {
            backend.push(geometry);
            let mut trace = OsString::from("enable=hda_audio_overrun,file=");
            trace.push(hda_overrun_log(path));
            vec![
                OsString::from("-audiodev"),
                backend,
                OsString::from("-device"),
                OsString::from("intel-hda,id=hda0"),
                OsString::from("-device"),
                OsString::from("hda-output,audiodev=snd0,bus=hda0.0"),
                OsString::from("-trace"),
                trace,
            ]
        }
        SoundCard::Usb => {
            backend.push(",out.mixing-engine=off");
            vec![
                OsString::from("-audiodev"),
                backend,
                OsString::from("-device"),
                OsString::from("qemu-xhci,id=usbaudio"),
                OsString::from("-device"),
                OsString::from("usb-audio,bus=usbaudio.0,audiodev=snd0"),
            ]
        }
    };
    args.extend([OsString::from("-icount"), OsString::from("shift=0")]);
    args
}

/// The block backend [`optical_disc_args`] attaches the disc as, which a
/// change of disc names.
const OPTICAL_DRIVE: &str = "optical0";

/// The arguments attaching [`Spec::optical_disc`]: an MMC drive on a
/// bulk-only USB mass-storage device behind its own `qemu-xhci` controller,
/// holding the image read-only as a CD. The same on every port, since the
/// controller is a PCI function on each board.
#[must_use]
pub fn optical_disc_args(spec: &Spec) -> Vec<OsString> {
    let Some(path) = spec.optical_disc.as_ref() else {
        return Vec::new();
    };
    let mut drive = OsString::from(format!(
        "if=none,id={OPTICAL_DRIVE},format=raw,media=cdrom,readonly=on,file="
    ));
    drive.push(path.as_os_str());
    [
        OsString::from("-device"),
        OsString::from("qemu-xhci,id=opticalhc"),
        OsString::from("-drive"),
        drive,
        OsString::from("-device"),
        OsString::from("usb-bot,bus=opticalhc.0,id=opticalbot"),
        OsString::from("-device"),
        OsString::from(format!("scsi-cd,bus=opticalbot.0,drive={OPTICAL_DRIVE}")),
    ]
    .into()
}

/// The controller [`usb_stick_args`] plugs every stick into.
const STICK_CONTROLLER: &str = "stickhc";

/// The arguments attaching [`Spec::usb_sticks`]: a `qemu-xhci` controller of
/// their own and, on it, a bulk-only `usb-storage` device per stick holding
/// its image writable, its medium fixed (`removable=off`) and its serial number
/// its own, so each device states an identity of its own. The same on every
/// port, since the controller is a PCI function on each board.
#[must_use]
pub fn usb_stick_args(spec: &Spec) -> Vec<OsString> {
    if spec.usb_sticks.is_empty() {
        return Vec::new();
    }
    let mut args = vec![
        OsString::from("-device"),
        OsString::from(format!("qemu-xhci,id={STICK_CONTROLLER}")),
    ];
    for (index, stick) in spec.usb_sticks.iter().enumerate() {
        let mut drive = OsString::from(format!("if=none,id=stick{index},format=raw,file="));
        drive.push(stick.image.as_os_str());
        args.extend([
            OsString::from("-drive"),
            drive,
            OsString::from("-device"),
            OsString::from(format!(
                "usb-storage,bus={STICK_CONTROLLER}.0,drive=stick{index},removable=off,serial={}",
                stick.serial
            )),
        ]);
    }
    args
}

/// The `-device` arguments for the virtio-input devices `spec` drives — or,
/// for an interactive session, the ones the window forwards a human's
/// keyboard, mouse and touchscreen to — each named `virtio-<kind><suffix>`
/// for the port's transport (`-device` on the virtio-mmio boards, x86_64's
/// `-pci,…`). Keyboard, then mouse, then touchscreen, so a scripted run
/// enumerates its devices in the order an interactive one does.
#[must_use]
pub fn input_device_args(spec: &Spec, suffix: &str) -> Vec<OsString> {
    let interactive = spec.session == SessionKind::WindowedInteractive;
    let keyboard = spec.input_keyboard.is_some() || !spec.input_typing.is_empty();
    [
        (keyboard, "keyboard"),
        (spec.devices.pointing.mouse, "mouse"),
        (spec.devices.pointing.touchscreen, "multitouch"),
    ]
    .into_iter()
    .filter(|&(driven, _)| driven || interactive)
    .flat_map(|(_, kind)| {
        [
            OsString::from("-device"),
            OsString::from(format!("virtio-{kind}{suffix}")),
        ]
    })
    .collect()
}

/// The options every virtio PCI function takes: the modern-only layout the
/// boot walk decodes, and, behind a translation unit, reaching memory
/// through it rather than around it.
pub(crate) fn virtio_pci_options(spec: &Spec) -> &'static str {
    if spec.dma_translation == DmaTranslation::Absent {
        "disable-legacy=on"
    } else {
        "disable-legacy=on,iommu_platform=on"
    }
}

/// The `-display` a test run draws through: none, or for a Venus GPU, whose
/// renderer needs an OpenGL display, the headless EGL one. Nothing for a
/// windowed run, whose back end the runner selects as it starts.
pub(crate) fn display_backend_args(spec: &Spec) -> Vec<OsString> {
    if spec.session != SessionKind::HeadlessTest {
        return Vec::new();
    }
    let backend = if spec.devices.display.venus() {
        "egl-headless"
    } else {
        "none"
    };
    vec!["-display".into(), backend.into()]
}

/// The run's display, attached to a board whose virtio devices sit on `bus`.
pub(crate) fn display_device_args(spec: &Spec, bus: VirtioBus) -> Vec<OsString> {
    let display = spec.devices.display.device(bus, virtio_pci_options(spec));
    display.map_or_else(Vec::new, |display| vec!["-device".into(), display.into()])
}

/// `edu` functions raising MSIs on demand, a slot each from
/// [`MESSAGE_SOURCE_SLOT`], for a vertical proving which messages the
/// interrupt translation lets through.
pub(crate) fn message_source_args(spec: &Spec) -> Vec<OsString> {
    (0..spec.devices.message_sources)
        .flat_map(|slot| {
            [
                "-device".into(),
                format!(
                    "edu,addr={:#x}",
                    u32::from(slot) + u32::from(MESSAGE_SOURCE_SLOT)
                )
                .into(),
            ]
        })
        .collect()
}

/// The input devices as PCI functions on an FDT board's host bridge, each
/// in a slot four past the last: the host's `interrupt-map` keys on the slot
/// modulo four, so every INTA pin lands on one line they all share.
pub(crate) fn shared_line_input_args(spec: &Spec) -> Vec<OsString> {
    let input = input_device_args(spec, &format!("-pci,{}", virtio_pci_options(spec)));
    // `input` is `-device <arg>` pairs.
    input
        .into_iter()
        .skip(1)
        .step_by(2)
        .zip((1u8..).step_by(4))
        .flat_map(|(mut arg, slot)| {
            arg.push(format!(",addr=0x{slot:x}"));
            [OsString::from("-device"), arg]
        })
        .collect()
}

/// Multiple of the inactivity budget that bounds a run's total wall clock
/// when the run does not declare a ceiling of its own.
///
/// The inactivity budget is already sized as the longest a *healthy* guest
/// may legitimately fall silent, which is an upper bound on any single phase
/// of its run; such a guest completes well inside one such budget. Two
/// whole budgets of wall clock therefore leave ample margin for host
/// co-scheduling — the matrix admits guests only up to a third of the host's
/// logical CPUs, so contention stretches a run by far less than this — while
/// still bounding a guest that has genuinely wedged.
///
/// The derivation holds only while total runtime really is a small multiple of
/// one phase. A guest whose success *is* one long continuous sweep breaks that
/// premise — its runtime scales with the work and with host load, not with how
/// long it may go quiet — so it declares an explicit ceiling instead
/// ([`Spec::with_runtime_ceiling`]). See [`Spec::runtime_ceiling`].
const RUNTIME_CEILING_BUDGETS: u32 = 2;

/// The QOM id a run's display device is attached under, which a screendump
/// names: on x86_64 the board's own VGA beside a `ramfb` is console 0.
pub const DISPLAY_ID: &str = "display0";

/// Bytes of the host-visible region a PCI virtio GPU carries, which the
/// device maps host-visible blobs into.
pub const VIRTIO_GPU_HOST_VISIBLE: u64 = 64 << 20;

/// The display device a run attaches, if any.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Display {
    /// None: the guest's console is its serial line.
    #[default]
    None,
    /// A QEMU `ramfb` device: a firmware-programmed linear framebuffer whose
    /// scan-out surface lives in guest RAM, its geometry programmed over the
    /// `fw_cfg` device the board carries.
    Ramfb,
    /// A virtio GPU offering a `width` × `height` mode, the board's only
    /// display: on x86_64 the default VGA is removed and the board is `q35`.
    VirtioGpu {
        /// The width the device's display information states.
        width: u32,
        /// The height it states.
        height: u32,
        /// Whether it takes Venus work: QEMU's OpenGL device with Venus and
        /// blob resources, run under its headless EGL display with Mesa's
        /// software Vulkan driver, so a vertical needs no GPU and draws the
        /// same on every host. It is a PCI function of whichever board.
        venus: bool,
    },
}

/// Where a board's virtio devices sit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VirtioBus {
    /// Functions of its PCI host.
    Pci,
    /// Its virtio-mmio transports, beside a PCI host.
    Mmio,
}

impl Display {
    /// The `-device` argument attaching `self` to a board whose virtio devices
    /// sit on `bus` and whose PCI functions take `pci`'s options; `None` for no
    /// display. A Venus GPU is a PCI function of any board, the one transport
    /// carrying the host-visible region it needs.
    pub(crate) fn device(self, bus: VirtioBus, pci: &str) -> Option<String> {
        match self {
            Self::None => None,
            Self::Ramfb => Some(format!("ramfb,id={DISPLAY_ID}")),
            Self::VirtioGpu {
                width,
                height,
                venus,
            } => {
                let mode = format!("id={DISPLAY_ID},xres={width},yres={height}");
                let region = format!("hostmem={VIRTIO_GPU_HOST_VISIBLE}");
                Some(match (bus, venus) {
                    (_, true) => {
                        format!("virtio-gpu-gl-pci,{mode},{region},venus=on,blob=on,{pci}")
                    }
                    (VirtioBus::Pci, false) => format!("virtio-gpu-pci,{mode},{region},{pci}"),
                    (VirtioBus::Mmio, false) => format!("virtio-gpu-device,{mode}"),
                })
            }
        }
    }

    /// Whether this is a GPU that takes Venus work.
    #[must_use]
    pub const fn venus(self) -> bool {
        matches!(self, Self::VirtioGpu { venus: true, .. })
    }

    /// The monitor command dumping this display's screen to `path`: the
    /// device is named, so the dump is of its console whatever else the board
    /// shows.
    #[must_use]
    pub fn screendump(self, path: &Path) -> String {
        match self {
            Self::None => format!("screendump {}", path.display()),
            Self::Ramfb | Self::VirtioGpu { .. } => {
                format!("screendump {} {DISPLAY_ID}", path.display())
            }
        }
    }
}

/// The optional emulated devices a run attaches beyond the board's own.
///
/// Grouped because "which devices does this guest see" is one question a run
/// answers once. As separate flags on [`Spec`] the answer was scattered, and
/// each new device widened a type every vertical constructs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AttachedDevices {
    /// The display the guest draws on.
    pub display: Display,
    /// A `virtio-crypto` device backed by QEMU's builtin cryptodev backend,
    /// for a vertical that drives a real offload engine. The backend offers
    /// AES-CBC, which is what the accelerator vertical checks the device's
    /// arithmetic against. Only the aarch64 argv honours it today.
    pub crypto_accelerator: bool,
    /// QEMU `edu` test functions on the board's PCI host, each raising an
    /// MSI whenever the guest asks it to, carrying the data the guest wrote
    /// to its MSI capability: a vertical proving which messages the
    /// interrupt translation lets through drives them. The aarch64 and
    /// riscv64 argvs honour it.
    pub message_sources: u8,
    /// The pointing devices beside the keyboard.
    pub pointing: PointingDevices,
    /// Where the input devices sit.
    pub input: InputPlacement,
}

/// Where a run's input devices sit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InputPlacement {
    /// The board's own place: virtio-mmio devices on aarch64 and riscv64,
    /// PCI functions on x86_64's root bus.
    #[default]
    Board,
    /// Behind a PCIe-to-PCI bridge, which tags their DMA with its own alias,
    /// so a translation unit sees the alias rather than the device. Only the
    /// translated x86_64 `q35` board has a PCIe root to hang it from.
    Bridged,
    /// PCI functions on an aarch64 or riscv64 `virt` board's generic host
    /// bridge, each in a slot four past the last, so the host's
    /// `interrupt-map` routes every INTA pin to one line.
    SharedLine,
}

/// The pointing devices a run attaches after its keyboard, in this order on
/// every port ([`input_device_args`]).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PointingDevices {
    /// A virtio mouse, driven over the human monitor.
    pub mouse: bool,
    /// A virtio multitouch touchscreen spanning the display, driven over the
    /// QMP control monitor the run then attaches.
    pub touchscreen: bool,
}

impl PointingDevices {
    /// Neither.
    pub const NONE: Self = Self {
        mouse: false,
        touchscreen: false,
    };

    /// Attach the device `action` is delivered through.
    pub const fn attach_for(&mut self, action: PointerAction) {
        match action {
            PointerAction::Move { .. }
            | PointerAction::Press(_)
            | PointerAction::Release(_)
            | PointerAction::Click(_)
            | PointerAction::Wheel(_) => self.mouse = true,
            PointerAction::Tap { .. } => self.touchscreen = true,
        }
    }
}

impl AttachedDevices {
    /// A run that attaches none of them: the board alone.
    pub const NONE: Self = Self {
        display: Display::None,
        crypto_accelerator: false,
        message_sources: 0,
        pointing: PointingDevices::NONE,
        input: InputPlacement::Board,
    };
}

/// How the board's PCI devices reach memory: directly, or through a
/// translation unit at the addresses the guest's domains give them. A board
/// with no such unit to attach refuses the run rather than start it
/// untranslated.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DmaTranslation {
    /// Directly, at the addresses the guest programs.
    #[default]
    Absent,
    /// Through an Intel VT-d unit: the x86_64 `q35` machine's `intel-iommu`.
    Vtd,
    /// Through an AMD-Vi unit: the x86_64 `q35` machine's `amd-iommu`.
    AmdVi,
    /// Through an Arm `SMMUv3` offering stage 1 alone: the aarch64
    /// `virt-9.1` machine's `iommu=smmuv3`.
    Smmuv3Stage1,
    /// Through an Arm `SMMUv3` offering both stages, of which the kernel
    /// takes stage 2: the `virt` machine's `iommu=smmuv3`.
    Smmuv3Stage2,
    /// Through a RISC-V IOMMU translating at the second stage: the riscv64
    /// `virt` machine's `iommu-sys`.
    RiscvStage2,
    /// Through a RISC-V IOMMU with the first stage alone: the same unit with
    /// `riscv-iommu-device.g-stage=false`.
    RiscvStage1,
    /// Through the paravirtual unit every board can attach: a
    /// `virtio-iommu-pci`, described by the ACPI VIOT on x86_64 and by the
    /// device tree elsewhere.
    VirtioIommu,
}

impl DmaTranslation {
    /// The architecture whose board can attach the unit; [`None`] for one
    /// every board can run.
    #[must_use]
    pub const fn arch(self) -> Option<Arch> {
        match self {
            Self::Absent | Self::VirtioIommu => None,
            Self::Vtd | Self::AmdVi => Some(Arch::X86_64),
            Self::Smmuv3Stage1 | Self::Smmuv3Stage2 => Some(Arch::Aarch64),
            Self::RiscvStage1 | Self::RiscvStage2 => Some(Arch::Riscv64),
        }
    }

    /// The unit as the device a run creates ahead of every device it
    /// translates — QEMU gives a PCI device an IOMMU address space only if
    /// the IOMMU exists first — or [`None`] for one the board builds itself.
    #[must_use]
    pub const fn unit_device(self) -> Option<&'static str> {
        match self {
            Self::Vtd => Some("intel-iommu,intremap=on,eim=on"),
            // QEMU leaves AMD-Vi's own translation off by default.
            Self::AmdVi => Some("amd-iommu,dma-remap=on,intremap=on,xtsup=on"),
            // In a slot of its own, whose INTx line on an FDT board no other
            // function's pin shares. QEMU's default granule is the host's
            // page, which on a 16 KiB-page host offers the kernel's 4 KiB
            // mappings nothing.
            Self::VirtioIommu => Some("virtio-iommu-pci,addr=0x2,granule=4k"),
            Self::Absent
            | Self::Smmuv3Stage1
            | Self::Smmuv3Stage2
            | Self::RiscvStage1
            | Self::RiscvStage2 => None,
        }
    }

    /// Whether the unit remaps interrupts: in extended mode, for a CPU with
    /// x2APIC.
    #[must_use]
    pub const fn remaps(self) -> bool {
        matches!(self, Self::Vtd | Self::AmdVi)
    }
}

/// The interrupt controllers a board is built with, where it offers a
/// choice.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InterruptControllers {
    /// The board's own default: aarch64 `virt`'s GICv2, riscv64 `virt`'s
    /// PLIC.
    #[default]
    Default,
    /// aarch64 `virt`'s GICv3, with its interrupt translation service.
    Gicv3,
    /// riscv64 `virt`'s AIA: an APLIC delivering by message to each hart's
    /// IMSIC.
    Aia,
}

impl InterruptControllers {
    /// The architecture whose board offers them; [`None`] for the default
    /// every board has.
    #[must_use]
    pub const fn arch(self) -> Option<Arch> {
        match self {
            Self::Default => None,
            Self::Gicv3 => Some(Arch::Aarch64),
            Self::Aia => Some(Arch::Riscv64),
        }
    }
}

/// The board a run boots, where it offers a choice: the unit in front of its
/// PCI devices, its interrupt controllers, and its CPU model.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Board {
    /// How the board's PCI devices reach memory.
    pub translation: DmaTranslation,
    /// Its interrupt controllers.
    pub interrupts: InterruptControllers,
    /// Its CPU model, `None` for the architecture's default. A vertical
    /// whose tree is dumped ahead of the run names the same model for the
    /// dump as its enrolment does for the run, by hand.
    pub cpu: Option<&'static str>,
    /// Whether its CPUs implement EL2 and enter the kernel there, as the
    /// Raspberry Pi firmware does. aarch64 only.
    pub virtualization: bool,
}

impl Board {
    /// The default board behind `translation`.
    #[must_use]
    pub const fn translated(translation: DmaTranslation) -> Self {
        Self {
            translation,
            interrupts: InterruptControllers::Default,
            cpu: None,
            virtualization: false,
        }
    }

    /// The same board built with `interrupts`.
    #[must_use]
    pub const fn with_interrupts(self, interrupts: InterruptControllers) -> Self {
        Self { interrupts, ..self }
    }

    /// The same board on the CPU model `cpu`.
    #[must_use]
    pub const fn with_cpu(self, cpu: &'static str) -> Self {
        Self {
            cpu: Some(cpu),
            ..self
        }
    }
}

/// Architecture-neutral configuration for a single QEMU test invocation.
///
/// Built by the caller (typically `cargo xtask test --qemu`) and consumed by
/// [`Runner::run`]. Fields that are *only* meaningful on one architecture
/// (RAM size, OVMF flags, debug-exit device, ISO build) live in the
/// per-arch modules (`x86_64`, etc.) rather than on `Spec` itself, so this
/// type stays honest as Stage 3b/3c/3d add their own ports.
///
/// Defaults appropriate for x86_64 UEFI boot live on
/// [`Spec::for_x86_64_kernel`].
#[derive(Debug)]
pub struct Spec {
    /// Architecture to target.
    pub arch: Arch,
    /// Path to the kernel ELF that QEMU will load.
    pub kernel: PathBuf,
    /// Number of emulated CPUs (`-smp`). Must be `>= 1`.
    pub cpus: u32,
    /// Inactivity (no-progress) budget: the longest the guest may produce no
    /// new serial output before the runner treats it as hung and kills QEMU.
    /// It is *not* a total-runtime deadline — every line the guest prints
    /// resets it — so a guest that is merely slow (co-scheduled, or on a slow
    /// host core) is never killed while it keeps making progress.
    ///
    /// It is also not the run's only bound: [`Spec::runtime_ceiling`] caps
    /// total wall clock, because a guest that keeps printing while never
    /// completing resets this heartbeat forever.
    pub timeout: Duration,
    /// Absolute wall-clock ceiling this run declared for itself, for a guest
    /// whose success requires long continuous work. `None` derives one from
    /// [`Spec::timeout`]; set it through [`Spec::with_runtime_ceiling`] and
    /// read it through [`Spec::runtime_ceiling`], which is the only bound the
    /// runner enforces.
    declared_runtime_ceiling: Option<Duration>,
    /// Guest RAM in mebibytes. `None` takes the per-arch default; set it
    /// through [`Spec::with_ram_mib`] and read it through
    /// [`Spec::ram_mib`], which is what the argv builders emit.
    declared_ram_mib: Option<u32>,
    /// A `-cpu` model overriding the target's default, for a vertical whose
    /// subject is a CPU capability the default lacks. `None` for every test
    /// that does not care; set through [`Spec::with_cpu`].
    cpu: Option<&'static str>,
    /// How an x86_64 board lays its CPUs out; set through
    /// [`Spec::with_x86_64_topology`].
    pub x86_64_topology: x86_64::Topology,
    /// Backing block devices attached as `virtio-blk-pci` functions, in
    /// declaration order. Empty for tests that need no storage.
    pub block_devices: Vec<BlockDevice>,
    /// Virtio network interfaces attached over QEMU user-mode networking,
    /// in declaration order. Empty for tests that need no network.
    pub net_devices: Vec<NetDevice>,
    /// The optional devices this run attaches beyond the board's own and the
    /// disks and interfaces above.
    pub devices: AttachedDevices,
    /// How the board's PCI devices reach memory.
    pub dma_translation: DmaTranslation,
    /// Whether the board's PCI host bypasses its translation unit, so the
    /// firmware declares a unit that translates none of its functions; set
    /// through [`Spec::with_pci_bypassing_unit`].
    pub pci_bypasses_unit: bool,
    /// The interrupt controllers the board is built with.
    pub interrupts: InterruptControllers,
    /// Whether the board's CPUs implement EL2, where the kernel is entered.
    /// aarch64 only; set through [`Spec::with_virtualization`].
    pub virtualization: bool,
    /// When `Some`, start the board's emulated real-time clock at this
    /// instant (Unix seconds) instead of the host clock, through QEMU's
    /// `-rtc base=<datetime>`. Every board QEMU models an RTC for — the
    /// aarch64 `virt` PL031, the riscv64 `virt` Goldfish RTC, the x86_64
    /// CMOS chip — reads it, so a vertical that drives a real clock-chip
    /// driver can assert the *value* it decoded rather than merely that it
    /// decoded something. `None` leaves the host clock, which is what every
    /// vertical without an RTC driver wants.
    pub rtc_base_unix_secs: Option<i64>,
    /// Where QEMU's `wav` audio backend writes what the emulated sound card
    /// received. `Some` attaches [`Self::sound_card`] behind that backend;
    /// `None` attaches no sound device at all — the path *is* the request,
    /// so a device with nowhere to record to cannot be configured.
    pub audio_wav_path: Option<PathBuf>,
    /// The sound card a capture records from.
    pub sound_card: SoundCard,
    /// A disc image a USB optical drive holds ([`optical_disc_args`]),
    /// read-only. `None` attaches no drive.
    pub optical_disc: Option<PathBuf>,
    /// USB sticks plugged into a `qemu-xhci` controller of their own
    /// ([`usb_stick_args`]), in declaration order. Empty attaches no
    /// controller.
    pub usb_sticks: Vec<UsbStick>,
    /// Extra arguments appended verbatim to the QEMU command line after the
    /// per-arch defaults. Use sparingly — they bypass the runner's input
    /// validation.
    pub extra_args: Vec<OsString>,
    /// When `Some`, attach a virtio keyboard ([`input_device_args`]) and
    /// inject the described key once the guest prints the readiness marker
    /// on the serial console.
    pub input_keyboard: Option<KeyInjection>,
    /// When non-empty, attach a virtio keyboard ([`input_device_args`]) and
    /// type each step's text through paced monitor `sendkey`s once that
    /// step's readiness marker has appeared — the scripted-dialogue path for
    /// a guest whose primary console is the display, where
    /// [`Spec::serial_input`] cannot reach. Steps run strictly in order: a
    /// step types only after the previous step finished *and* its own marker
    /// was seen.
    pub input_typing: Vec<KeyTyping>,
    /// When non-empty, inject the described pointer actions strictly in
    /// order, each once its readiness marker has appeared on the serial
    /// console and every earlier-requested screendump has verified, through
    /// the devices [`Spec::with_pointer_step`] attached; empty injects
    /// nothing.
    pub pointer_script: Vec<PointerStep>,
    /// When `true`, the pointer script is an upper *bound* on the gesture
    /// rather than an exchange to exhaust: an unsent tail is not a failure.
    /// See [`Spec::with_bounded_pointer_script`].
    bounded_pointer_script: bool,
    /// When non-empty, pipe QEMU's stdin and replay the steps in order:
    /// each waits for its readiness marker on the serial console (past
    /// the previous step's match) before writing its line. Empty leaves
    /// stdin closed (`null`). Used by the interactive-session verticals.
    pub serial_input: Vec<SerialInjection>,
    /// When non-empty, take the screendumps of the guest's
    /// display strictly in order, each once its readiness marker appears,
    /// holding later dumps and any still-unsent pointer steps back until
    /// the current dumped image has been read back and fully parsed — so
    /// a witness chain "present → dump → injection → guest PASS" is
    /// strictly ordered and no dump can be truncated by the guest
    /// exiting. Empty takes no dump.
    pub screendumps: Vec<Screendump>,
    /// When non-empty, send each raw QEMU-monitor command in order, each
    /// once its readiness marker has appeared the required number of times
    /// on the serial console. Used for deterministic device-state changes a
    /// guest cannot make itself (e.g. `set_link net0 off` to fail a bond
    /// member over mid-flow). A run that exits before every command was
    /// sent fails.
    pub monitor_commands: Vec<MonitorCommand>,
    /// How the session presents itself to a human. Only the aarch64
    /// argv honours it today.
    pub session: SessionKind,
    /// When `Some(marker)`, a guest-initiated machine **reset** — QEMU
    /// exiting with process status `0` under `-no-reboot`, rather than with
    /// the pass status — is the intended success signal, accepted **only**
    /// when the captured serial also contains `marker`. This is how the
    /// pre-boot Supervisor's one-way destructive `memtest` takeover verticals
    /// pass: a takeover cannot report a status, it resets the real hardware.
    /// The marker gate keeps a crash that merely resets the machine failing
    /// loud: it never printed the marker. `None` (the default) leaves
    /// [`Outcome::from_qemu_status`] to judge the run.
    pub reset_success_marker: Option<String>,
    /// When `Some`, the run ends as a pass once the guest prints this and every
    /// script is done: how a kernel built to ship, which has no status to
    /// report to an emulator, shows that it came up. Set through
    /// [`Spec::with_success_witness`].
    pub success_witness: Option<String>,
    /// The Raspberry Pi 4 the run boots in place of the `virt` board. aarch64
    /// only; set through [`Spec::for_raspberry_pi_4`].
    pub raspberry_pi_4: Option<aarch64::RaspberryPi4>,
    /// When `Some`, the **harness-driven** completion signal: the run ends the
    /// moment the out-of-guest observer (the harness-side `netpeer` link peer)
    /// reaches a verdict, passing on [`Observation::Confirmed`] and failing
    /// with the observer's own reason on [`Observation::Abandoned`].
    ///
    /// It exists for two-process verticals whose success is proven outside the
    /// guest: the guest must *not* self-terminate on an intermediate witness,
    /// because the observer's confirming event is the **last** link in the
    /// causal chain (e.g. the peer receiving the guest's echo reply) and a
    /// guest self-exit races — and loses to — that reply leaving the machine.
    /// With this gate the guest stays alive and serving until the observer has
    /// its proof, so teardown can never precede it.
    ///
    /// Such a guest never falls silent, so the inactivity heartbeat cannot
    /// fire and the absolute [`Spec::runtime_ceiling`] would otherwise be the
    /// only backstop — which reports an observer that stopped watching as a
    /// guest that never finished, and takes the whole ceiling to do it.
    /// Carrying the abandonment reason is what keeps that diagnosis on the
    /// side the fault is actually on. `None` (the default) leaves the run
    /// driven solely by the guest.
    pub completion_gate: Option<Arc<ObserverGate>>,
}

/// What the out-of-guest observer has concluded about a gated run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Observation {
    /// Still watching: no verdict yet, so the run continues.
    #[default]
    Watching,
    /// The confirming, last-in-chain event occurred. The run is a pass.
    Confirmed,
    /// The observer stopped watching without confirming, for this reason.
    /// No later confirmation is possible, so the run ends here rather than
    /// waiting out a ceiling that would then misreport it as a guest fault.
    Abandoned(String),
}

/// The observer's verdict, shared between the observer thread and the runner.
///
/// Poisoning is recovered rather than propagated: a panicking observer must
/// still be able to end its run, and the state behind the lock is a plain
/// enum that no partial write can corrupt.
#[derive(Debug, Default)]
pub struct ObserverGate {
    state: Mutex<Observation>,
}

impl ObserverGate {
    /// Record that the confirming event occurred.
    pub fn confirm(&self) {
        *self.locked() = Observation::Confirmed;
    }

    /// Record that the observer stopped watching without confirming.
    ///
    /// A confirmation already reached is never overwritten: the two race
    /// whenever an observer meets its verdict and *then* fails to shut down
    /// cleanly, and the confirmation is the load-bearing one.
    pub fn abandon(&self, reason: impl Into<String>) {
        let mut state = self.locked();
        if *state == Observation::Watching {
            *state = Observation::Abandoned(reason.into());
        }
    }

    /// The current verdict.
    #[must_use]
    pub fn observation(&self) -> Observation {
        self.locked().clone()
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, Observation> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// How a QEMU session presents itself to a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// Headless test run: `-display none`, no human input devices — the
    /// deterministic [`Runner::run`] shape every vertical uses.
    HeadlessTest,
    /// Interactive windowed session: QEMU's default display backend
    /// (cocoa/gtk/sdl) so the guest's `ramfb` scan-out is visible, plus
    /// the window's keyboard, mouse and touchscreen input
    /// ([`input_device_args`]) — the [`Runner::run_interactive`] shape
    /// `cargo xtask run` launches.
    WindowedInteractive,
}

impl Spec {
    /// `arch` booting `kernel` on its board alone: one CPU, nothing attached,
    /// nothing scripted, a 60 s inactivity budget.
    fn minimal(arch: Arch, kernel: PathBuf) -> Self {
        Self {
            arch,
            kernel,
            cpus: 1,
            timeout: Duration::from_secs(60),
            declared_runtime_ceiling: None,
            declared_ram_mib: None,
            cpu: None,
            x86_64_topology: x86_64::Topology::Dense,
            block_devices: Vec::new(),
            net_devices: Vec::new(),
            devices: AttachedDevices::NONE,
            dma_translation: DmaTranslation::Absent,
            pci_bypasses_unit: false,
            interrupts: InterruptControllers::Default,
            virtualization: false,
            rtc_base_unix_secs: None,
            audio_wav_path: None,
            optical_disc: None,
            usb_sticks: Vec::new(),
            sound_card: crate::SoundCard::Virtio,
            extra_args: Vec::new(),
            input_keyboard: None,
            input_typing: Vec::new(),
            pointer_script: Vec::new(),
            bounded_pointer_script: false,
            serial_input: Vec::new(),
            screendumps: Vec::new(),
            monitor_commands: Vec::new(),
            session: SessionKind::HeadlessTest,
            reset_success_marker: None,
            success_witness: None,
            raspberry_pi_4: None,
            completion_gate: None,
        }
    }

    /// Minimal x86_64 UEFI-boot spec suitable for a Stage-2 QEMU integration
    /// test. Defaults: single CPU, 60 s inactivity budget. The default guest
    /// RAM and firmware come from the [`x86_64`] module.
    #[must_use]
    pub fn for_x86_64_kernel(kernel: impl Into<PathBuf>) -> Self {
        Self::minimal(Arch::X86_64, kernel.into())
    }

    /// Override the CPU count. Clamped at `>= 1` because `-smp 0` is
    /// rejected by every QEMU we target.
    #[must_use]
    pub fn with_cpus(mut self, cpus: u32) -> Self {
        self.cpus = cpus.max(1);
        self
    }

    /// Override the guest RAM size, in mebibytes.
    ///
    /// The per-arch default is comfortable headroom for a test kernel, not a
    /// figure any vertical is meant to depend on. A vertical overrides it
    /// when the *amount* of RAM is the thing under test — the x86_64
    /// direct-map vertical needs more RAM than the floor of the map the boot
    /// trampoline lays to prove the boot path widens it. Clamped at `>= 1`
    /// because `-m 0` is rejected by every QEMU we target.
    #[must_use]
    pub fn with_ram_mib(mut self, ram_mib: u32) -> Self {
        self.declared_ram_mib = Some(ram_mib.max(1));
        self
    }

    /// Override the `-cpu` model, for a vertical whose subject is a CPU
    /// capability the target's default model does not exercise: an FP-save
    /// flavour, or a supervisor protection. On x86_64 the runner enforces it,
    /// so an accelerator that cannot supply a feature it names refuses to boot.
    #[must_use]
    pub fn with_cpu(mut self, cpu: &'static str) -> Self {
        self.cpu = Some(cpu);
        self
    }

    /// Lay the x86_64 board's CPUs out as `topology` says. Ignored on every
    /// other arch.
    #[must_use]
    pub fn with_x86_64_topology(mut self, topology: x86_64::Topology) -> Self {
        self.x86_64_topology = topology;
        self
    }

    /// The kernel ELF a failed run's report names its addresses from.
    fn symbols(&self) -> &Path {
        self.raspberry_pi_4
            .as_ref()
            .map_or(&self.kernel, |board| &board.elf)
    }

    /// Guest RAM in mebibytes: this run's declared size, or the per-arch
    /// default. The one value every argv builder emits.
    #[must_use]
    pub fn ram_mib(&self) -> u32 {
        self.declared_ram_mib.unwrap_or(match self.arch {
            Arch::X86_64 => x86_64::DEFAULT_RAM_MIB,
            Arch::Aarch64 => aarch64::DEFAULT_RAM_MIB,
            Arch::Riscv64 => riscv64::DEFAULT_RAM_MIB,
        })
    }

    /// Override the inactivity (no-progress) budget.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Absolute wall-clock ceiling for the whole run.
    ///
    /// The inactivity heartbeat ([`Spec::timeout`]) only catches a guest that
    /// stops talking. A guest that keeps printing while making no progress —
    /// a service retrying a failed request on a timer, a choreography waiting
    /// on a witness that never arrives — resets that heartbeat forever, so
    /// without this ceiling its run never ends and the whole matrix stalls
    /// behind it. Exceeding it is [`Outcome::RuntimeCeilingExceeded`].
    ///
    /// Derived from the inactivity budget unless the run declared a ceiling of
    /// its own ([`Spec::with_runtime_ceiling`]), so an ordinary test carries
    /// one number and its two bounds cannot drift apart.
    ///
    /// A declared ceiling below the inactivity budget would fire before a
    /// silent guest could ever be declared hung, so the budget is the floor.
    #[must_use]
    pub fn runtime_ceiling(&self) -> Duration {
        self.declared_runtime_ceiling
            .unwrap_or(self.timeout * RUNTIME_CEILING_BUDGETS)
            .max(self.timeout)
    }

    /// Declare this run's absolute wall-clock ceiling explicitly, for a guest
    /// whose success genuinely requires long continuous work.
    ///
    /// The derived default (twice the inactivity budget) assumes total runtime
    /// is a small multiple of one phase of a run. That is false for a guest
    /// whose whole job is one long sweep — the pre-boot Supervisor's
    /// whole-RAM memtest takeover, which must complete a full pass over guest
    /// RAM before the harness resets it: its runtime scales with the RAM it
    /// sweeps and with host contention, so a multiple of "how long it may go
    /// quiet" bounds nothing about it and kills it mid-sweep under load.
    /// Declaring the ceiling keeps the silence budget sharp for what it does
    /// measure while bounding total runtime by the work actually asked for.
    #[must_use]
    pub fn with_runtime_ceiling(mut self, ceiling: Duration) -> Self {
        self.declared_runtime_ceiling = Some(ceiling);
        self
    }

    /// Accept a guest-initiated machine **reset** (QEMU exit status `0` under
    /// `-no-reboot`) as success, but **only** when the captured serial also
    /// contains `marker`. See [`Spec::reset_success_marker`]: this is the
    /// success signal for a run whose guest deliberately resets the machine
    /// rather than reporting a status (the pre-boot Supervisor's one-way
    /// destructive `memtest` takeover), with the marker gate keeping a
    /// crash-into-reset failing loud.
    #[must_use]
    pub fn with_reset_success_marker(mut self, marker: impl Into<String>) -> Self {
        self.reset_success_marker = Some(marker.into());
        self
    }

    /// End the run as a pass once the guest prints `witness` and every script is
    /// done. See [`Spec::success_witness`].
    #[must_use]
    pub fn with_success_witness(mut self, witness: impl Into<String>) -> Self {
        self.success_witness = Some(witness.into());
        self
    }

    /// End the run as soon as `gate` reaches a verdict, killing QEMU at that
    /// instant: a pass on a confirmation, a failure carrying the observer's
    /// reason on an abandonment. See [`Spec::completion_gate`].
    #[must_use]
    pub fn with_completion_gate(mut self, gate: Arc<ObserverGate>) -> Self {
        self.completion_gate = Some(gate);
        self
    }

    /// Minimal riscv64 `virt`-board spec suitable for a QEMU integration
    /// test. Defaults: single CPU, 60 s inactivity budget. The default guest
    /// RAM and firmware come from the [`riscv64`] module.
    #[must_use]
    pub fn for_riscv64_kernel(kernel: impl Into<PathBuf>) -> Self {
        Self::minimal(Arch::Riscv64, kernel.into())
    }

    /// Minimal aarch64 `virt`-board spec suitable for a QEMU integration
    /// test. Defaults: single CPU, 60 s inactivity budget. The default guest
    /// RAM, CPU model, and result protocol come from the [`aarch64`] module.
    #[must_use]
    pub fn for_aarch64_kernel(kernel: impl Into<PathBuf>) -> Self {
        Self::minimal(Arch::Aarch64, kernel.into())
    }

    /// A Raspberry Pi 4 as its firmware leaves it to `kernel`, the flat image
    /// it loads, with `board`'s tree and card.
    #[must_use]
    pub fn for_raspberry_pi_4(kernel: impl Into<PathBuf>, board: aarch64::RaspberryPi4) -> Self {
        Self {
            cpus: aarch64::RASPBERRY_PI_4_CPUS,
            raspberry_pi_4: Some(board),
            ..Self::minimal(Arch::Aarch64, kernel.into())
        }
    }

    /// Attach a raw backing image as an additional virtio block device.
    /// On x86_64 it surfaces as a `virtio-blk-pci` function; on riscv64
    /// as a `virtio-blk-device` on the `virt` board's virtio-mmio bus.
    /// Prepare the image's contents with [`disk::plant_raw_disk`] before
    /// [`Runner::run`].
    #[must_use]
    pub fn with_virtio_blk(mut self, image: impl Into<PathBuf>) -> Self {
        self.block_devices.push(BlockDevice {
            image: image.into(),
        });
        self
    }

    /// Attach a virtio network interface backed by a QEMU `dgram` netdev
    /// over the given unix datagram socket pair (QEMU binds `qemu_sock`
    /// and sends guest frames to `peer_sock`, which the harness binds),
    /// capturing every frame on it to `pcap` (in `pcap` format) so the
    /// host harness can verify the on-wire exchange after
    /// [`Runner::run`]. Bind `peer_sock` *before* the run so no early
    /// guest frame is dropped.
    #[must_use]
    pub fn with_virtio_net_dgram(
        mut self,
        qemu_sock: impl Into<PathBuf>,
        peer_sock: impl Into<PathBuf>,
        pcap: impl Into<PathBuf>,
    ) -> Self {
        self.net_devices.push(NetDevice {
            backend: NetBackend::Dgram {
                qemu_sock: qemu_sock.into(),
                peer_sock: peer_sock.into(),
            },
            pcap: Some(pcap.into()),
            mac: None,
        });
        self
    }

    /// Like [`Self::with_virtio_net_dgram`] but pins the device's MAC
    /// address, so a guest that forms its IPv6 link-local address from the
    /// device MAC (EUI-64) is reachable at a MAC the host peer knows ahead
    /// of the run. `mac` is a QEMU MAC string (`"aa:bb:cc:dd:ee:ff"`).
    #[must_use]
    pub fn with_virtio_net_dgram_mac(
        mut self,
        qemu_sock: impl Into<PathBuf>,
        peer_sock: impl Into<PathBuf>,
        pcap: impl Into<PathBuf>,
        mac: impl Into<String>,
    ) -> Self {
        self.net_devices.push(NetDevice {
            backend: NetBackend::Dgram {
                qemu_sock: qemu_sock.into(),
                peer_sock: peer_sock.into(),
            },
            pcap: Some(pcap.into()),
            mac: Some(mac.into()),
        });
        self
    }

    /// Attach a virtio network interface on QEMU's built-in user-mode
    /// network ([`NetBackend::User`]): the guest leases an address from
    /// QEMU's own DHCP server, resolves through its DNS forwarder, and
    /// reaches the outside world through its NAT — with no host
    /// privileges and no host network setup.
    ///
    /// The device MAC is pinned to `mac` (a QEMU MAC string,
    /// `"aa:bb:cc:dd:ee:ff"`), so a guest whose `network.conf` binds the
    /// interface by `match.mac` finds the identity it was configured
    /// against. No `pcap` is attached: unlike a bounded vertical, a
    /// session on this backing runs as long as a human keeps it open, and
    /// a capture of it would grow without bound.
    #[must_use]
    pub fn with_virtio_net_user(mut self, mac: impl Into<String>) -> Self {
        self.net_devices.push(NetDevice {
            backend: NetBackend::User,
            pcap: None,
            mac: Some(mac.into()),
        });
        self
    }

    /// Attach `display` as the guest's display.
    #[must_use]
    pub fn with_display(mut self, display: Display) -> Self {
        self.devices.display = display;
        self
    }

    /// Attach `card` behind QEMU's `wav` audio backend, recording what the
    /// emulated card receives into `path`.
    ///
    /// Any file already at `path` is left alone here — the caller removes a
    /// stale capture before the run, exactly as it does for a screendump, so
    /// an assertion can never read the previous run's bytes.
    #[must_use]
    pub fn with_audio_capture(mut self, path: impl Into<PathBuf>, card: SoundCard) -> Self {
        self.audio_wav_path = Some(path.into());
        self.sound_card = card;
        self
    }

    /// Attach a USB optical drive holding the disc image at `path`
    /// ([`optical_disc_args`]).
    #[must_use]
    pub fn with_optical_disc(mut self, path: impl Into<PathBuf>) -> Self {
        self.optical_disc = Some(path.into());
        self
    }

    /// Change the disc in the [`with_optical_disc`](Self::with_optical_disc)
    /// drive for the image at `path` once `ready_marker` has appeared: the
    /// eject and insert a person makes at the drive, which the guest reads
    /// as a change of medium.
    #[must_use]
    pub fn with_optical_disc_change(self, ready_marker: impl Into<String>, path: &Path) -> Self {
        let command = format!(
            "change {OPTICAL_DRIVE} \"{}\" raw read-only",
            path.display()
        );
        self.with_monitor_command(ready_marker, 1, command)
    }

    /// Plug in a USB stick holding the raw disk image at `image`, its device
    /// reporting `serial` ([`usb_stick_args`]). The image is written to, so a
    /// caller hands each run a copy of its own.
    #[must_use]
    pub fn with_usb_stick(mut self, image: impl Into<PathBuf>, serial: &'static str) -> Self {
        self.usb_sticks.push(UsbStick {
            image: image.into(),
            serial,
        });
        self
    }

    /// Attach a `virtio-crypto` device backed by QEMU's builtin cryptodev
    /// backend, so a vertical can drive a real offload engine and check the
    /// bytes it produced.
    #[must_use]
    pub fn with_crypto_accelerator(mut self) -> Self {
        self.devices.crypto_accelerator = true;
        self
    }

    /// Attach `count` QEMU `edu` test functions to the PCI host, each in a
    /// slot of its own from 2 up, for a vertical that raises MSIs on demand.
    #[must_use]
    pub fn with_message_sources(mut self, count: u8) -> Self {
        self.devices.message_sources = count;
        self
    }

    /// Put the translation unit `unit` in front of the PCI devices, so every
    /// virtio function reaches memory through the domain the guest gave it.
    #[must_use]
    pub fn with_dma_translation(mut self, unit: DmaTranslation) -> Self {
        self.dma_translation = unit;
        self
    }

    /// Have the board's PCI host bypass its translation unit: the unit is
    /// declared and translates none of the host's functions. Only the x86_64
    /// `q35` board's host is set to.
    #[must_use]
    pub fn with_pci_bypassing_unit(mut self) -> Self {
        self.pci_bypasses_unit = true;
        self
    }

    /// Build the board with `interrupts`.
    #[must_use]
    pub fn with_interrupts(mut self, interrupts: InterruptControllers) -> Self {
        self.interrupts = interrupts;
        self
    }

    /// Build the board with EL2 and enter the kernel there, as the Raspberry
    /// Pi firmware does.
    #[must_use]
    pub fn with_virtualization(mut self) -> Self {
        self.virtualization = true;
        self
    }

    /// The board this run boots.
    #[must_use]
    pub const fn board(&self) -> Board {
        Board {
            translation: self.dma_translation,
            interrupts: self.interrupts,
            cpu: self.cpu,
            virtualization: self.virtualization,
        }
    }

    /// Put the input devices behind a PCIe-to-PCI bridge
    /// ([`InputPlacement::Bridged`]).
    #[must_use]
    pub fn with_input_bridge(mut self) -> Self {
        self.devices.input = InputPlacement::Bridged;
        self
    }

    /// Put the input devices on the board's PCI host, sharing one INTx line
    /// ([`InputPlacement::SharedLine`]).
    #[must_use]
    pub fn with_shared_line_input(mut self) -> Self {
        self.devices.input = InputPlacement::SharedLine;
        self
    }

    /// Start the board's emulated real-time clock at `unix_secs` rather
    /// than the host clock, so a clock-chip driver's decoded reading is a
    /// value the vertical can assert against.
    #[must_use]
    pub fn with_rtc_base(mut self, unix_secs: i64) -> Self {
        self.rtc_base_unix_secs = Some(unix_secs);
        self
    }

    /// Attach a `virtio-keyboard-device` and inject `key` (a QEMU
    /// `QKeyCode` name, e.g. `"a"`) once the guest prints `ready_marker`
    /// on the serial console. Used by the aarch64 virtio-input vertical
    /// to make a real device→driver input event deterministic without
    /// guest-side interactivity.
    #[must_use]
    pub fn with_virtio_keyboard(
        mut self,
        ready_marker: impl Into<String>,
        key: impl Into<String>,
    ) -> Self {
        self.input_keyboard = Some(KeyInjection {
            ready_marker: ready_marker.into(),
            key: key.into(),
            ready_occurrences: 1,
        });
        self
    }

    /// Require the keyboard injection's readiness marker to appear `n`
    /// times (clamped at `>= 1`) before the key is sent. Used with
    /// [`Self::with_virtio_mouse`]: each virtio-input node arms its own
    /// driver instance and prints the marker once, so the injection
    /// waits until every instance — the keyboard's included — is armed.
    /// A no-op when no keyboard injection was requested.
    #[must_use]
    pub fn with_keyboard_ready_occurrences(mut self, n: u32) -> Self {
        if let Some(k) = &mut self.input_keyboard {
            k.ready_occurrences = n.max(1);
        }
        self
    }

    /// Append one typed-text step: attach a `virtio-keyboard-device` and
    /// type `text` through paced monitor `sendkey`s once `ready_marker`
    /// has appeared `occurrences` times (clamped at `>= 1`) on the serial
    /// console. Call repeatedly to script a whole seat-keyboard dialogue
    /// (passphrase → login → choice → …); the steps run strictly in
    /// order, each gated on its own marker after the previous step
    /// finished. Used by a vertical whose guest console is the display:
    /// each step's characters buffer as type-ahead until the guest reads
    /// them.
    #[must_use]
    pub fn with_typed_keys(
        mut self,
        ready_marker: impl Into<String>,
        occurrences: u32,
        text: impl Into<String>,
    ) -> Self {
        self.input_typing.push(KeyTyping {
            ready_marker: ready_marker.into(),
            ready_occurrences: occurrences.max(1),
            keys: TypedKeys::Text(text.into()),
        });
        self
    }

    /// Append one step pressing `keys`, in the same ordered, marker-gated
    /// sequence as [`Self::with_typed_keys`].
    #[must_use]
    pub fn with_named_keys(
        mut self,
        ready_marker: impl Into<String>,
        occurrences: u32,
        keys: &[NamedKey],
    ) -> Self {
        self.input_typing.push(KeyTyping {
            ready_marker: ready_marker.into(),
            ready_occurrences: occurrences.max(1),
            keys: TypedKeys::Named(keys.to_vec()),
        });
        self
    }

    /// Append one screendump of the guest display into `path`,
    /// taken once `ready_marker` has appeared `occurrences` times
    /// (clamped at `>= 1`) on the serial console. Dumps run strictly in
    /// declaration order; later dumps and still-unsent pointer steps are
    /// held back until the current dumped image parses completely, so a
    /// PASS chain ending on a pointer witness cannot outrun any dump.
    #[must_use]
    pub fn with_screendump(
        mut self,
        ready_marker: impl Into<String>,
        occurrences: u32,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.screendumps.push(Screendump {
            ready_marker: ready_marker.into(),
            ready_occurrences: occurrences.max(1),
            path: path.into(),
        });
        self
    }

    /// Attach a `virtio-mouse-device` after the keyboard — the same
    /// two-identical-virtio-input-nodes topology an interactive session
    /// presents. Used by the autoload-input vertical to prove the
    /// keyboard driver instance is still loaded and delivering when a
    /// pointer sibling matches the same driver bundle.
    #[must_use]
    pub fn with_virtio_mouse(mut self) -> Self {
        self.devices.pointing.mouse = true;
        self
    }

    /// Append one step to the ordered pointer-injection script, fired
    /// once `ready_marker` has appeared `occurrences` times (clamped at
    /// `>= 1`) on the serial console, after every earlier step. Also
    /// attaches the device the action targets, so a spec cannot ask for
    /// pointer input with no device to deliver it to.
    #[must_use]
    pub fn with_pointer_step(
        mut self,
        ready_marker: impl Into<String>,
        occurrences: u32,
        action: PointerAction,
    ) -> Self {
        self.devices.pointing.attach_for(action);
        self.pointer_script.push(PointerStep {
            ready_marker: ready_marker.into(),
            ready_occurrences: occurrences.max(1),
            action,
        });
        self
    }

    /// Declare the pointer script an upper *bound* on the gesture rather
    /// than an exchange to be exhausted: a tail of steps the run never
    /// reaches is not a failure.
    ///
    /// The default is the opposite, and stays the default: a vertical whose
    /// device-driven exchange never happened must not pass on the guest's own
    /// exit status, so an unsent step normally fails the run. That is the
    /// right rule for a *choreography* — type here, click there, expect this.
    ///
    /// It is the wrong rule for a script that repeats one gesture until the
    /// guest reports a *state*, because the number of repetitions the state
    /// needs is not knowable when the script is built. Pinning it to a count
    /// is the load-dependence this flag exists to remove: too few never reach
    /// the state, too many drive the machine past it. What attests the gesture
    /// there is not the script's length but the guest's own witnesses and the
    /// screendumps — both still required, and neither reachable without the
    /// gesture — so exhausting the script adds nothing to what is already
    /// proven.
    ///
    /// The script must still *start*: a run that sent no step at all fails as
    /// before, so a bounded script cannot become a script that never fired.
    #[must_use]
    pub fn with_bounded_pointer_script(mut self) -> Self {
        self.bounded_pointer_script = true;
        self
    }

    /// Append one step to the serial-input script: pipe QEMU's stdin and
    /// write `line` to the guest's serial input once the guest prints
    /// `ready_marker` on the serial console, past the previous step's match,
    /// and `delay_after_marker` has elapsed. Call repeatedly to script a whole
    /// exchange (prompt → reply → next prompt → …); the steps replay strictly
    /// in order, and a run that exits before every step was sent fails. Used
    /// by the interactive-session verticals to type at the blocked login and
    /// to reproduce deliberate human pauses deterministically.
    #[must_use]
    pub fn with_serial_input(
        mut self,
        ready_marker: impl Into<String>,
        delay_after_marker: Duration,
        line: impl Into<String>,
    ) -> Self {
        self.serial_input.push(SerialInjection {
            ready_marker: ready_marker.into(),
            witness: false,
            delay_after_marker,
            line: line.into(),
        });
        self
    }

    /// Append one scripted step gated on a one-shot witness: written once
    /// `ready_marker` has appeared anywhere on the serial console, before or
    /// after the previous step's match, and `delay_after_marker` has elapsed.
    /// For a record a run emits exactly once — which a cursor that had already
    /// passed it would wait on for ever — never for a prompt.
    #[must_use]
    pub fn with_serial_witness(
        mut self,
        ready_marker: impl Into<String>,
        delay_after_marker: Duration,
        line: impl Into<String>,
    ) -> Self {
        self.serial_input.push(SerialInjection {
            ready_marker: ready_marker.into(),
            witness: true,
            delay_after_marker,
            line: line.into(),
        });
        self
    }

    /// Append one raw QEMU-monitor command, sent once `ready_marker` has
    /// appeared `occurrences` times (clamped at `>= 1`) on the serial
    /// console. Commands run strictly in declaration order; a run that
    /// exits before every command was sent fails. Used for deterministic
    /// device-state changes a guest cannot make itself (e.g.
    /// `set_link net0 off` to fail a bond member over mid-flow).
    #[must_use]
    pub fn with_monitor_command(
        mut self,
        ready_marker: impl Into<String>,
        occurrences: u32,
        command: impl Into<String>,
    ) -> Self {
        self.monitor_commands.push(MonitorCommand {
            ready_marker: ready_marker.into(),
            ready_occurrences: occurrences.max(1),
            command: command.into(),
        });
        self
    }

    /// Present QEMU's default windowed display and attach human-driven
    /// virtio keyboard and mouse devices — the interactive session shape
    /// [`Runner::run_interactive`] launches for `cargo xtask run`.
    #[must_use]
    pub fn windowed_interactive(mut self) -> Self {
        self.session = SessionKind::WindowedInteractive;
        self
    }
}

/// How [`Runner`] starts every process it runs, tells its starter once one
/// has been reaped, and says what it is doing: the caller's, so a supervisor
/// that tracks its children, and sets what they inherit, sees each one this
/// crate starts and decides where its diagnostics go.
pub trait Launch {
    /// Spawn `cmd`. Where `on_terminal` holds it must stay in the caller's
    /// own process group, as a session on the caller's terminal must;
    /// otherwise it may lead a group of its own.
    ///
    /// # Errors
    ///
    /// Why `cmd` could not be spawned.
    fn spawn(&self, cmd: &mut Command, on_terminal: bool) -> io::Result<Child>;

    /// The child `pid`, started by [`Launch::spawn`], has been reaped.
    fn reaped(&self, pid: u32);

    /// Write the diagnostic `args`, a line of its own.
    fn note(&self, args: std::fmt::Arguments<'_>);
}

/// A [`Launch`] that spawns each process as `Command` does, in the caller's
/// own group whatever `on_terminal` says, and tracks nothing, for a caller
/// with no children of its own to account for.
pub struct Direct;

impl Launch for Direct {
    fn spawn(&self, cmd: &mut Command, _on_terminal: bool) -> io::Result<Child> {
        cmd.spawn()
    }

    fn reaped(&self, _pid: u32) {}

    fn note(&self, args: std::fmt::Arguments<'_>) {
        let _ = writeln!(io::stderr(), "{args}");
    }
}

/// QEMU runner.
///
/// `Runner` is intentionally tiny: a single [`Runner::run`] entry point that
/// translates a [`Spec`] into a child process, waits for it under a deadline,
/// and returns an [`Outcome`]. Anything more elaborate (parallel runs, `JUnit`
/// output, …) lives in `tools/xtask` so this crate stays trivially auditable.
pub struct Runner;

impl Runner {
    /// Execute a single QEMU integration test.
    ///
    /// # Errors
    ///
    /// Returns `Err` only if QEMU itself could not be spawned (missing
    /// binary, OS-level failure). Test failures are reported through
    /// [`Outcome`], not through `Err` — that distinction is what lets the
    /// caller print a clean failure report instead of an opaque error.
    pub fn run(spec: &Spec, launch: &dyn Launch) -> io::Result<Outcome> {
        validate_boot_inputs(spec)?;

        // Every port boots the kernel ELF directly — x86_64 via QEMU's
        // PVH `-kernel` loader, riscv64 via OpenSBI (`-bios default` +
        // `-kernel`), aarch64 via QEMU's `-kernel` loader — so the
        // kernel ELF *is* the boot artifact and no boot media is built.
        let mut cmd = Command::new(spec.arch.qemu_binary());
        match spec.arch {
            Arch::X86_64 => x86_64::push_argv(&mut cmd, spec, &spec.kernel),
            Arch::Riscv64 => riscv64::push_argv(&mut cmd, spec, &spec.kernel),
            Arch::Aarch64 => aarch64::push_argv(&mut cmd, spec, &spec.kernel),
        }
        // Caller-supplied extras are appended *after* the per-arch defaults
        // so a developer can override them ad-hoc (e.g. `-d int,cpu_reset`).
        for a in &spec.extra_args {
            cmd.arg(a);
        }
        if spec.devices.display.venus() {
            let driver = software_vulkan_driver(&vulkan_driver_dirs())?;
            cmd.env("VK_DRIVER_FILES", &driver);
            cmd.env("VK_ICD_FILENAMES", &driver);
        }

        // Every run gets a human monitor, even one that injects nothing: a
        // guest killed as hung is interrogated over it first, so the report
        // says what the CPUs were doing.
        let reserve = |role| {
            ReservedSocket::reserve(role)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        };
        let monitor = reserve("mon")?;
        attach_monitor(&mut cmd, &monitor, "tairix-mon", "readline");
        let control = if spec.devices.pointing.touchscreen {
            let control = reserve("qmp")?;
            attach_monitor(&mut cmd, &control, "tairix-qmp", "control");
            Some(control)
        } else {
            None
        };
        let viewer = if spec.devices.display.venus() && !spec.screendumps.is_empty() {
            let viewer = reserve("vnc")?;
            let mut server = OsString::from("unix:");
            server.push(viewer.path());
            server.push(format!(",display={DISPLAY_ID}"));
            cmd.arg("-vnc").arg(server);
            Some(viewer)
        } else {
            None
        };

        if std::env::var_os("TAIRIX_QEMU_DEBUG").is_some() {
            launch.note(format_args!("tairix-qemu: {cmd:?}"));
        }
        // Serial input rides the `-serial stdio` console: pipe stdin only
        // when a vertical asked to type at the guest, otherwise keep it
        // closed so no stray host input can reach the guest (deterministic, non-interactive runs).
        if spec.serial_input.is_empty() {
            cmd.stdin(Stdio::null());
        } else {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let child = launch.spawn(&mut cmd, false)?;
        let pid = child.id();
        let servers = Servers { control, viewer };
        let outcome = supervise(child, spec, Some(&monitor), servers);
        launch.reaped(pid);
        outcome
    }

    /// Launch QEMU as an **interactive** session and wait for it to end.
    ///
    /// The developer-facing sibling of [`Runner::run`] (`cargo xtask
    /// run`): stdio is inherited, so the guest's `-serial stdio` console
    /// is the caller's own terminal; no wall-clock deadline is applied
    /// and nothing is captured — the session ends when the user closes
    /// the QEMU window, the guest powers off, or the caller interrupts
    /// it. Pair with [`Spec::windowed_interactive`] for a visible
    /// display and human keyboard/mouse input.
    ///
    /// # Errors
    ///
    /// Returns `Err` if a boot input is missing or QEMU could not be
    /// spawned. The `Ok` value is QEMU's raw process exit status code
    /// (`-1` when terminated by a signal); an interactive session has no
    /// pass/fail protocol, so no [`Outcome`] is decoded.
    pub fn run_interactive(spec: &Spec, launch: &dyn Launch) -> io::Result<i32> {
        validate_boot_inputs(spec)?;

        // A windowed session must open a real host window. QEMU's *implicit*
        // default display is not portable — a build without GTK/SDL silently
        // falls back to a headless VNC server and no window ever appears — so
        // select a binary and windowing backend explicitly and fail loud if
        // none can present a window.
        let interactive = (spec.session == SessionKind::WindowedInteractive)
            .then(|| display::select_interactive(spec.arch.qemu_binary(), launch))
            .transpose()
            .map_err(|e| io::Error::new(io::ErrorKind::NotFound, e))?;

        let program: PathBuf = match &interactive {
            Some(sel) => sel.binary.clone(),
            None => PathBuf::from(spec.arch.qemu_binary()),
        };
        let mut cmd = Command::new(&program);
        match spec.arch {
            Arch::X86_64 => x86_64::push_argv(&mut cmd, spec, &spec.kernel),
            Arch::Riscv64 => riscv64::push_argv(&mut cmd, spec, &spec.kernel),
            Arch::Aarch64 => aarch64::push_argv(&mut cmd, spec, &spec.kernel),
        }
        // The per-arch builders omit `-display` for a windowed session; the
        // chosen windowing backend is appended here, in one place, so the
        // selection logic is never duplicated across ports.
        if let Some(sel) = &interactive {
            cmd.arg("-display");
            cmd.arg(sel.backend.qemu_name());
            launch.note(format_args!(
                "tairix-qemu: [run] interactive display via {} -display {}",
                program.display(),
                sel.backend.qemu_name(),
            ));
        }
        for a in &spec.extra_args {
            cmd.arg(a);
        }
        if std::env::var_os("TAIRIX_QEMU_DEBUG").is_some() {
            launch.note(format_args!("tairix-qemu: {cmd:?}"));
        }
        // The caller's terminal *is* the guest serial console: inherit
        // all three stdio streams and simply wait — in the foreground,
        // with no deadline — for the user to end the session.
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());
        let mut child = launch.spawn(&mut cmd, true)?;
        let status = child.wait();
        launch.reaped(child.id());
        Ok(status?.code().unwrap_or(-1))
    }
}

/// Fail closed before spawning QEMU if the kernel ELF or a backing image
/// is missing: QEMU would otherwise abort mid-boot with an opaque error
/// the caller could only report as a generic failure.
fn validate_boot_inputs(spec: &Spec) -> io::Result<()> {
    // A run that asked for translation and got none would pass on DMA that
    // never crossed a unit.
    if spec
        .dma_translation
        .arch()
        .is_some_and(|arch| arch != spec.arch)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("no DMA translation unit to attach on {:?}", spec.arch),
        ));
    }
    if spec.interrupts.arch().is_some_and(|arch| arch != spec.arch) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "no {:?} interrupt controllers on {:?}",
                spec.interrupts, spec.arch
            ),
        ));
    }
    // The bridge hangs from the `q35` PCIe root, which only a translated
    // x86_64 run boots.
    let refused = match spec.devices.input {
        InputPlacement::Board => None,
        InputPlacement::Bridged => (spec.arch != Arch::X86_64
            || spec.dma_translation == DmaTranslation::Absent)
            .then_some("an input bridge needs the translated x86_64 q35 board"),
        InputPlacement::SharedLine => (!matches!(spec.arch, Arch::Aarch64 | Arch::Riscv64))
            .then_some("a shared input line needs an aarch64 or riscv64 virt board"),
    }
    .or_else(|| {
        (spec.dma_translation == DmaTranslation::VirtioIommu && spec.devices.message_sources > 0)
            .then_some("the virtio-iommu takes the slot the first message source would")
    })
    .or_else(|| {
        (spec.pci_bypasses_unit
            && (spec.arch != Arch::X86_64 || spec.dma_translation == DmaTranslation::Absent))
            .then_some("only the translated x86_64 q35 board's PCI host bypasses its unit")
    })
    .or_else(|| {
        (spec.devices.display.venus() && spec.session != SessionKind::HeadlessTest)
            .then_some("a Venus GPU renders through the headless display only a test run has")
    })
    .or_else(|| {
        (spec.raspberry_pi_4.is_some()
            && (spec.arch != Arch::Aarch64
                || spec.devices != AttachedDevices::NONE
                || !spec.block_devices.is_empty()
                || !spec.net_devices.is_empty()))
        .then_some("the Raspberry Pi 4 model is an aarch64 board with no virtio bus")
    });
    if let Some(refused) = refused {
        return Err(io::Error::new(io::ErrorKind::Unsupported, refused));
    }
    if !spec.kernel.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("kernel ELF not found: {}", spec.kernel.display()),
        ));
    }
    let disks = spec
        .block_devices
        .iter()
        .map(|dev| ("virtio-blk backing image", &dev.image));
    let board = spec
        .raspberry_pi_4
        .iter()
        .flat_map(|board| [("device tree", &board.tree), ("SD card image", &board.card)]);
    for (what, path) in disks.chain(board) {
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{what} not found: {}", path.display()),
            ));
        }
    }
    Ok(())
}

/// The library Mesa's software Vulkan driver, lavapipe, is.
const SOFTWARE_VULKAN_LIBRARY: &str = "libvulkan_lvp.so";

/// The directories the Vulkan loader reads driver manifests from: each data
/// directory's `vulkan/icd.d`, then the system configuration's.
fn vulkan_driver_dirs() -> Vec<PathBuf> {
    let data = std::env::var_os("XDG_DATA_DIRS")
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| OsString::from("/usr/local/share:/usr/share"));
    std::env::split_paths(&data)
        .map(|dir| dir.join("vulkan/icd.d"))
        .chain([PathBuf::from("/etc/vulkan/icd.d")])
        .collect()
}

/// The manifest of Mesa's software Vulkan driver among `dirs`, the first in
/// directory and name order, which a Venus GPU's host renders through.
///
/// # Errors
///
/// [`io::ErrorKind::NotFound`] where none of `dirs` holds one.
fn software_vulkan_driver(dirs: &[PathBuf]) -> io::Result<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut manifests: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        manifests.sort();
        let lavapipe = manifests.into_iter().find(|manifest| {
            std::fs::read_to_string(manifest).is_ok_and(|text| {
                text.lines().any(|line| {
                    line.contains("\"library_path\"") && line.contains(SOFTWARE_VULKAN_LIBRARY)
                })
            })
        });
        if let Some(lavapipe) = lavapipe {
            return Ok(lavapipe);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "a Venus GPU renders through Mesa's software Vulkan driver, and no manifest naming \
             {SOFTWARE_VULKAN_LIBRARY} is installed (Debian/Ubuntu: mesa-vulkan-drivers)"
        ),
    ))
}

/// Attach a QEMU monitor in `mode` (`readline` or `control`) on `socket`,
/// which QEMU creates at startup as the server the runner connects to.
fn attach_monitor(cmd: &mut Command, socket: &ReservedSocket, id: &str, mode: &str) {
    let mut chardev = OsString::from(format!("socket,id={id},server=on,wait=off,path="));
    chardev.push(socket.path());
    cmd.arg("-chardev").arg(chardev);
    cmd.arg("-mon").arg(format!("chardev={id},mode={mode}"));
}

/// What QEMU serves a run beside its human monitor, each where it needs one.
#[derive(Default)]
struct Servers {
    /// The control monitor the touchscreen's taps are sent over.
    control: Option<ReservedSocket>,
    /// The VNC server the screen is read through.
    viewer: Option<ReservedSocket>,
}

/// Supervise a spawned QEMU child to completion: drain its serial output
/// on a background thread, inject a key once the guest signals readiness
/// (if requested), enforce the inactivity deadline, and assemble the
/// [`Outcome`].
///
/// Split out of [`Runner::run`] so the spawn-and-validate path and the
/// wait loop each stay within one screen.
fn supervise(
    mut child: Child,
    spec: &Spec,
    monitor: Option<&ReservedSocket>,
    servers: Servers,
) -> io::Result<Outcome> {
    // The inactivity heartbeat: the guest is declared hung once `spec.timeout`
    // elapses with no new serial output. A guest that is merely running slowly
    // — co-scheduled with the rest of the matrix, or landed on a slow host core
    // — keeps emitting boot and progress output, so its heartbeat keeps
    // resetting and it is never killed for being slow. That is what makes this
    // bound immune to host load, and in turn lets the matrix run guests
    // concurrently without a slow guest degrading into a flaky timeout.
    let mut heartbeat = ProgressClock::new(Instant::now());
    // The absolute ceiling, which every run carries because the heartbeat
    // cannot bound a guest that keeps talking while making no progress: a
    // service retrying a failed request on a timer, or a choreography waiting
    // on a witness that never arrives, resets the heartbeat forever. It also
    // bounds a gated run whose out-of-guest observer never confirms the round
    // trip — there the guest deliberately does not self-exit at all.
    //
    // The two bounds diagnose different faults: the heartbeat catches a guest
    // that stopped talking, the ceiling one that never finished. Which fired,
    // and how long the guest had been silent when it did, is reported rather
    // than collapsed into one "timeout" — that distinction is the difference
    // between hunting a guest-side stall and hunting a live-but-stuck guest,
    // and its absence once cost a long hunt.
    let run_start = Instant::now();

    let SerialDrain {
        captured,
        flags,
        fatal,
        reader,
    } = spawn_serial_drain(&mut child, spec);
    let mut reader = Some(reader);

    // The piped stdin handle the serial injection writes through. Held
    // for the rest of the run: dropping it closes the guest's serial
    // input, and QEMU treats a closed stdio chardev as console EOF.
    let mut serial_stdin = child.stdin.take();

    // Drain stderr on its own thread too. QEMU writes its own startup and
    // runtime diagnostics there (not to the guest serial console), so a
    // failure to even reach the guest — a corrupted pflash store, a bad
    // device argument — would otherwise leave the serial log empty with
    // nothing explaining the non-zero exit. Reading it also stops QEMU
    // wedging on a full stderr pipe (no flaky tests).
    let captured_err = Arc::new(Mutex::new(String::new()));
    let err_reader = {
        let captured_err = Arc::clone(&captured_err);
        let stderr = child.stderr.take();
        std::thread::spawn(move || drain_stream(stderr, &captured_err, &[], None))
    };
    let mut err_reader = Some(err_reader);

    let mut injections = InjectionState::new(spec, servers);
    // Serial-input script cursor: the next step to send, and the byte
    // offset in the captured serial log just past the previous step's
    // matched marker. Matching only ever advances, so each marker must
    // arrive in order and a repeated prompt (e.g. a second `Username: `
    // after a refused login) anchors its own step rather than re-firing
    // on the first occurrence.
    let mut serial_script = SerialScriptState::default();
    let done = run_wait_loop(WaitLoop {
        child: &mut child,
        spec,
        monitor,
        reader: &mut reader,
        err_reader: &mut err_reader,
        serial_stdin: &mut serial_stdin,
        captured: &captured,
        markers: flags.markers(),
        witness: &flags.witness,
        injections: &mut injections,
        serial_script: &mut serial_script,
        heartbeat: &mut heartbeat,
        run_start,
        fatal: &fatal,
    })?;

    // The child has exited (or been killed); the reader thread sees
    // EOF on the closed pipe and finishes. Drop the monitor connections
    // and the guest's serial input pipe only now, once the run is
    // complete.
    drop(injections);
    drop(serial_stdin);
    let drain_failure = finish_drain(reader.take(), "serial output")
        .or_else(|| finish_drain(err_reader.take(), "qemu stderr"));
    // Decided only once the drain has joined, so a record the guest wrote
    // just before it exited is not missed: a kernel that wrote one died,
    // whatever the run did afterwards.
    let done = match (done, fatal.record(), drain_failure) {
        (read @ DoneReason::Fatal { .. }, _, _) => read,
        (_, Some(record), _) => DoneReason::Fatal {
            record: record.to_owned(),
            cpu_state: CpuState::unavailable(String::from(
                "unavailable: QEMU exited before its state was read\n",
            )),
        },
        (_, None, Some(reason)) => DoneReason::DrainFailed(reason),
        (done, None, None) => done,
    };
    let mut serial = captured
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    append_stderr(&mut serial, &captured_err);
    Ok(outcome_from_done(done, spec, serial))
}

/// The running state the QEMU supervision wait-loop drives while a guest is
/// alive. Bundled into one borrow so [`run_wait_loop`] takes a single argument
/// rather than a dozen; every field is borrowed from [`supervise`], which
/// keeps ownership for the post-loop drain and outcome assembly.
struct WaitLoop<'a> {
    /// The spawned QEMU child being supervised.
    child: &'a mut Child,
    /// The test spec: deadline, injections, and optional completion gate.
    spec: &'a Spec,
    /// The human monitor every run attaches.
    monitor: Option<&'a ReservedSocket>,
    /// The serial-drain thread handle, polled for an early drain failure.
    reader: &'a mut Option<std::thread::JoinHandle<io::Result<()>>>,
    /// The stderr-drain thread handle, polled for an early drain failure.
    err_reader: &'a mut Option<std::thread::JoinHandle<io::Result<()>>>,
    /// The guest's serial input pipe the serial-input script writes through.
    serial_stdin: &'a mut Option<ChildStdin>,
    /// Everything the guest has printed on serial so far.
    captured: &'a Arc<Mutex<String>>,
    /// The per-injection readiness flags the injector consults each tick.
    markers: InjectionMarkers<'a>,
    /// Whether the guest has printed its success witness.
    witness: &'a AtomicBool,
    /// The ordered key/pointer/dump/monitor injection cursor.
    injections: &'a mut InjectionState,
    /// The serial-input script cursor.
    serial_script: &'a mut SerialScriptState,
    /// The inactivity heartbeat.
    heartbeat: &'a mut ProgressClock,
    /// Absolute run start, against which the runtime ceiling is measured.
    run_start: Instant,
    /// The fatal record, once the guest has written one.
    fatal: &'a FatalWatch,
}

/// How a run that ends on a signal other than its exit should end now, given
/// whether its witness is `printed` and what its scripts still `owed`, or
/// `None` while it should go on.
///
/// Split out of the poll loop so the mapping is assertable without a guest:
/// the loop's own coverage costs a QEMU boot, and the branch that matters most
/// here is the one that only fires when something has already gone wrong.
fn completion(
    spec: &Spec,
    printed: bool,
    owed: impl FnOnce() -> Option<String>,
) -> Option<DoneReason> {
    let signalled = match spec.completion_gate.as_ref().map(|gate| gate.observation()) {
        Some(Observation::Abandoned(reason)) => {
            return Some(DoneReason::ObserverAbandoned(reason));
        }
        Some(Observation::Confirmed) => true,
        Some(Observation::Watching) => false,
        None => printed,
    };
    // A run whose scripted exchange is still under way is not done, whatever
    // was seen of it: it runs on until the script completes or the run times
    // out naming the step it owes.
    (signalled && owed().is_none()).then_some(DoneReason::Completed)
}

/// Poll a running QEMU guest to completion and report why it finished.
///
/// Split out of [`supervise`] so the spawn/validate path and the wait loop
/// each stay within one screen. The deadline model is documented on
/// [`supervise`] and [`ProgressClock`]: an inactivity heartbeat that catches a
/// guest which stopped talking, plus an absolute runtime ceiling that catches
/// one which never finishes.
fn run_wait_loop(mut cx: WaitLoop<'_>) -> io::Result<DoneReason> {
    let done = guest_end(&mut cx);
    // One that exited on its own is reaped already.
    let _ = cx.child.kill();
    let _ = cx.child.wait();
    done
}

/// Poll the guest until something says it is over: the reason, its CPUs read
/// where the reason carries them, with the guest still running unless it exited.
fn guest_end(cx: &mut WaitLoop<'_>) -> io::Result<DoneReason> {
    let WaitLoop {
        child,
        spec,
        monitor,
        reader,
        err_reader,
        serial_stdin,
        captured,
        markers,
        witness,
        injections,
        serial_script,
        heartbeat,
        run_start,
        fatal,
    } = cx;
    // Poll for completion in short ticks so the deadline is precise to
    // the millisecond. We deliberately do *not* sleep until the deadline
    // and then check once: that pattern adds up to `timeout` of latency
    // for fast-failing tests, which would slow `cargo xtask ci`.
    let tick = Duration::from_millis(25);
    let mut serial_closed = false;
    loop {
        // A kernel that wrote its fatal record has stopped for good, so the
        // verdict is in: nothing further the guest does can change it.
        if let Some(record) = fatal.record() {
            let record = record.to_owned();
            let cpu_state = injections.cpu_report(*monitor, spec.symbols(), fault_site(&record));
            return Ok(DoneReason::Fatal { record, cpu_state });
        }
        // The out-of-guest observer has reached a verdict, or the guest has
        // printed its witness. Act on it before waiting on the guest: in
        // either mode the guest never self-exits, so nothing else can end the
        // run on time.
        if let Some(done) = completion(spec, witness.load(Ordering::Acquire), || {
            unfinished_scripts(spec, serial_script, injections, captured)
        }) {
            return Ok(done);
        }
        if let Some(status) = child.try_wait()? {
            let owed = unfinished_scripts(spec, serial_script, injections, captured);
            return Ok(exit_reason(owed, status));
        }
        if let Some(result) = completed_drain_result(reader, "serial output") {
            serial_closed = result.is_ok();
            if let Err(reason) = result {
                return Ok(DoneReason::DrainFailed(reason));
            }
        }
        if let Some(Err(reason)) = completed_drain_result(err_reader, "qemu stderr") {
            return Ok(DoneReason::DrainFailed(reason));
        }
        if let Err(e) = injections.drive(spec, *monitor, markers) {
            return Ok(DoneReason::InjectionFailed(e));
        }
        let advanced = advance_serial_script(
            &spec.serial_input,
            captured,
            serial_stdin,
            serial_script,
            Instant::now(),
        );
        if let Err(e) = advanced {
            return Ok(DoneReason::InjectionFailed(format!(
                "serial input injection failed at step {}: {e}",
                serial_script.step
            )));
        }
        // Any new serial output is forward progress: reset the heartbeat so a
        // guest that is alive but slow is never mistaken for a hung one. The
        // captured log only ever grows, so its length is a cheap, monotonic
        // progress signal.
        let serial_len = captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        heartbeat.observe(serial_len, Instant::now());
        // A run that never completes must fail loud instead of hanging,
        // whatever the guest is doing — including a guest that keeps talking,
        // which the inactivity heartbeat would never declare hung. The silence
        // at the kill rides along in the report, because it is what
        // distinguishes a live guest that never completed from one that
        // stalled and went quiet.
        if run_start.elapsed() >= spec.runtime_ceiling() {
            let silent_for = heartbeat.idle_for(Instant::now());
            // Interrogate the guest *before* killing it: once QEMU is gone
            // the only evidence left is the transcript, which is exactly the
            // evidence that has already run out.
            let cpu_state = injections.cpu_report(*monitor, spec.symbols(), None);
            return Ok(DoneReason::CeilingExceeded {
                silent_for,
                cpu_state,
                script_pending: unfinished_scripts(spec, serial_script, injections, captured),
            });
        }
        if heartbeat.idle_for(Instant::now()) >= spec.timeout {
            // Strict, no-retry kill, with the guest's own CPU state read off
            // the monitor first so one occurrence is diagnosable.
            let cpu_state = injections.cpu_report(*monitor, spec.symbols(), None);
            return Ok(if serial_closed {
                DoneReason::DrainFailed(String::from("serial output closed before QEMU exited"))
            } else {
                DoneReason::TimedOut {
                    cpu_state,
                    script_pending: unfinished_scripts(spec, serial_script, injections, captured),
                }
            });
        }
        std::thread::sleep(tick);
    }
}

/// Inactivity heartbeat for the supervision loop.
///
/// Tracks the high-water mark of the guest's captured serial length and the
/// instant it last grew. Because the guest's serial log only ever grows, its
/// length is a cheap monotonic proxy for "the guest is doing something": every
/// increase resets the heartbeat. [`idle_for`](Self::idle_for) then reports how
/// long the guest has produced nothing, which the loop compares against
/// `spec.timeout`. This makes the deadline a *no-progress* ceiling rather than
/// a total-runtime one, so a guest that is merely slow (co-scheduled, or on a
/// slow host core) is never killed while it keeps emitting output.
struct ProgressClock {
    /// Largest captured serial length observed so far.
    seen_len: usize,
    /// Instant the captured length last increased (the last sign of life).
    last_progress: Instant,
}

impl ProgressClock {
    /// Start the heartbeat at `now` with no output yet observed.
    fn new(now: Instant) -> Self {
        Self {
            seen_len: 0,
            last_progress: now,
        }
    }

    /// Record the current captured serial length. Returns `true` and resets
    /// the heartbeat to `now` when the length grew (the guest made progress);
    /// returns `false` and leaves the heartbeat untouched otherwise.
    fn observe(&mut self, len: usize, now: Instant) -> bool {
        if len > self.seen_len {
            self.seen_len = len;
            self.last_progress = now;
            true
        } else {
            false
        }
    }

    /// How long the guest has produced no new serial output as of `now`.
    fn idle_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_progress)
    }
}

/// Append a runner-side note to the captured transcript under the
/// `tairix-qemu:` banner, so the report explains why the run was cut short
/// exactly as a guest diagnostic would. A run with nothing to say adds
/// nothing, keeping a clean transcript clean.
fn note_on_transcript(serial: &mut String, note: Option<&str>) {
    let Some(note) = note else { return };
    if !serial.is_empty() && !serial.ends_with('\n') {
        serial.push('\n');
    }
    serial.push_str("tairix-qemu: ");
    serial.push_str(note);
    serial.push('\n');
}

/// Convert the completed supervision reason and captured output into the
/// public outcome.
fn outcome_from_done(done: DoneReason, spec: &Spec, mut serial: String) -> Outcome {
    match done {
        DoneReason::Exited(code) => {
            // A guest whose only exit is a machine reset reports success by
            // it, and the marker is what tells that reset from a crash's.
            if let Some(marker) = &spec.reset_success_marker {
                if code == 0 && serial.contains(marker.as_str()) {
                    return Outcome::Pass { serial };
                }
                return Outcome::Fail {
                    status: code,
                    serial,
                };
            }
            Outcome::from_qemu_status(code, serial)
        }
        DoneReason::Completed => Outcome::Pass { serial },
        DoneReason::TimedOut {
            cpu_state,
            script_pending,
        } => {
            note_on_transcript(&mut serial, script_pending.as_deref());
            Outcome::Timeout {
                budget: spec.timeout,
                serial,
                cpu_state,
            }
        }
        DoneReason::CeilingExceeded {
            silent_for,
            cpu_state,
            script_pending,
        } => {
            note_on_transcript(&mut serial, script_pending.as_deref());
            Outcome::RuntimeCeilingExceeded {
                ceiling: spec.runtime_ceiling(),
                silent_for,
                serial,
                cpu_state,
            }
        }
        DoneReason::InjectionFailed(reason)
        | DoneReason::DrainFailed(reason)
        | DoneReason::ObserverAbandoned(reason) => {
            note_on_transcript(&mut serial, Some(&reason));
            Outcome::Fail { status: -1, serial }
        }
        DoneReason::Fatal { record, cpu_state } => Outcome::Fatal {
            record,
            serial,
            cpu_state,
        },
    }
}

/// Advance the ordered serial-input script as far as the captured serial
/// log currently allows: for each remaining step whose readiness marker
/// has arrived *past the previous step's match*, write its line to the
/// guest's serial input and move the cursor on. Matching only ever
/// advances through the log, so a repeated prompt anchors its own step.
///
/// `state` carries the script cursor, pending delay, and byte position between
/// poll ticks;
/// the matched end of a marker is a UTF-8 boundary (it follows a complete
/// marker match), so the next slice start is always valid.
///
/// # Errors
///
/// Returns the write error when the guest's stdin pipe is missing or the
/// write/flush fails; the caller turns it into an injection failure.
#[derive(Default)]
struct SerialScriptState {
    step: usize,
    search_from: usize,
    matched: Option<PendingSerialStep>,
}

impl SerialScriptState {
    /// Why the scripted exchange is unfinished, or [`None`] once every step
    /// was sent.
    ///
    /// Reported on *every* way a run can end short, because it is the fact
    /// that assigns the failure: a step still waiting on its marker means the
    /// runner never typed, so the guest cannot be blamed for not answering,
    /// whereas a marker matched with the line part-written says the guest was
    /// typed at and stopped consuming. Without it a killed run reads as a
    /// guest that simply never completed.
    fn incomplete_reason(&self, steps: &[SerialInjection]) -> Option<String> {
        let step = steps.get(self.step)?;
        let progress = match &self.matched {
            None => format!("its marker {:?} was never seen", step.ready_marker),
            Some(pending) => format!(
                "its marker {:?} matched and {} of {} bytes of {:?} were typed",
                step.ready_marker,
                pending.byte,
                step.line.len(),
                step.line,
            ),
        };
        Some(format!(
            "serial input script incomplete: {} of {} steps sent ({progress})",
            self.step,
            steps.len(),
        ))
    }
}

struct PendingSerialStep {
    matched_end: usize,
    send_at: Instant,
    byte: usize,
}

fn advance_serial_script<W: Write>(
    steps: &[SerialInjection],
    captured: &Mutex<String>,
    serial_stdin: &mut Option<W>,
    state: &mut SerialScriptState,
    now: Instant,
) -> io::Result<()> {
    while state.step < steps.len() {
        let serial_step = &steps[state.step];
        if state.matched.is_none() {
            let from = if serial_step.witness {
                0
            } else {
                state.search_from
            };
            let found = {
                let log = captured
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                log[from..]
                    .find(&serial_step.ready_marker)
                    .map(|at| from + at + serial_step.ready_marker.len())
            };
            let Some(matched_end) = found else { break };
            state.matched = Some(PendingSerialStep {
                matched_end,
                send_at: now + serial_step.delay_after_marker,
                byte: 0,
            });
        }
        let Some(pending) = state.matched.as_mut() else {
            break;
        };
        if now < pending.send_at {
            break;
        }
        if let Some(byte) = serial_step.line.as_bytes().get(pending.byte) {
            // Safe to use stdin: `run` piped it because the script is
            // non-empty. One byte per supervision tick models human typing
            // and cannot burst an emulated UART FIFO with a whole line.
            let stdin = serial_stdin
                .as_mut()
                .ok_or_else(|| io::Error::other("qemu stdin pipe missing"))?;
            stdin.write_all(core::slice::from_ref(byte))?;
            stdin.flush()?;
            pending.byte += 1;
            if pending.byte < serial_step.line.len() {
                break;
            }
        }
        state.search_from = state.search_from.max(pending.matched_end);
        state.step += 1;
        state.matched = None;
    }
    Ok(())
}

/// Append QEMU's captured stderr to the serial log under a labelled
/// banner, but only when it carried something.
///
/// The serial console (stdout) is the guest's own output; QEMU's stderr
/// is the host emulator's. Folding a non-empty stderr into the reported
/// log — rather than discarding it — is what makes a guest that never
/// reached its serial console (e.g. a status-1 exit on a corrupted
/// pflash store) diagnosable instead of an opaque empty log. An empty
/// stderr adds no banner so a clean run's log stays uncluttered.
fn append_stderr(serial: &mut String, captured_err: &Mutex<String>) {
    let stderr = captured_err
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if stderr.trim().is_empty() {
        return;
    }
    if !serial.is_empty() && !serial.ends_with('\n') {
        serial.push('\n');
    }
    serial.push_str("--- qemu stderr ---\n");
    serial.push_str(&stderr);
    if !serial.ends_with('\n') {
        serial.push('\n');
    }
}

/// Why the wait loop ended. Keeps serial assembly out of the loop body so
/// the captured log is read once, after the reader thread is joined.
enum DoneReason {
    /// The child exited with this status code.
    Exited(i32),
    /// The guest fell silent for the whole inactivity budget; the child was
    /// killed. Carries the per-vCPU state read off the monitor before the
    /// kill.
    TimedOut {
        /// The guest's CPUs at the kill.
        cpu_state: CpuState,
        /// The scripted exchange left unfinished at the kill, if any.
        script_pending: Option<String>,
    },
    /// The run hit its absolute wall-clock ceiling while still alive; the
    /// child was killed. Carries how long the guest had been silent, which
    /// separates a live-but-never-completing guest from one stalled at a
    /// fixed point.
    CeilingExceeded {
        /// How long the guest had produced no serial output at the kill.
        silent_for: Duration,
        /// The guest's CPUs at the kill.
        cpu_state: CpuState,
        /// The scripted exchange left unfinished at the kill, if any.
        script_pending: Option<String>,
    },
    /// The out-of-guest observer (the `netpeer` link peer) confirmed success
    /// ([`Spec::completion_gate`]) or the guest printed its witness
    /// ([`Spec::success_witness`]), with every script done, so the child was
    /// killed and the run scored `Pass`.
    Completed,
    /// The [`Spec::completion_gate`]'s observer stopped watching without
    /// confirming; the child was killed. The message is the observer's own
    /// reason, which is the diagnosis — a run left to expire on its ceiling
    /// instead would report the guest as the thing that never finished.
    ObserverAbandoned(String),
    /// A requested key/serial injection could not be delivered; the
    /// child was killed. The message explains which injection and why.
    InjectionFailed(String),
    /// A QEMU output drain failed, panicked, or closed before the child;
    /// the child was killed. The message identifies the failed channel.
    DrainFailed(String),
    /// The guest wrote a fatal record ([`FatalWatch`]); the child was
    /// killed once its CPU state was read.
    Fatal {
        /// The record.
        record: String,
        /// The guest's CPUs at the record.
        cpu_state: CpuState,
    },
}

/// What the human monitor prints when it is ready for a command: as a
/// connection opens, and after each command's reply, which it therefore ends.
const MONITOR_PROMPT: &str = "(qemu) ";

/// Longest one monitor read blocks, so a reply that never ends is given up
/// at the report's deadline rather than waited on past it.
const MONITOR_READ_SLICE: Duration = Duration::from_millis(250);

/// Total wall clock a CPU report may spend on the monitor.
///
/// The report is taken at the one moment the run has already concluded
/// something is wrong, so it must never itself become a second thing that
/// hangs. A responsive monitor answers the whole report in milliseconds;
/// this is orders of magnitude more than that.
const MONITOR_READ_BUDGET: Duration = Duration::from_secs(10);

/// Bytes of one monitor reply a CPU report will hold. A register dump is a
/// few kilobytes per vCPU and a stack dump about a hundred; this bounds a
/// monitor that will not stop talking.
const MONITOR_READ_MAX_BYTES: usize = 256 * 1024;

/// Words of each core's stack a CPU report reads, from its stack pointer up:
/// 32 KiB, past the fatal report's own frames to the fault's and what led to
/// it, inside the monitor read's byte bound.
const STACK_DUMP_WORDS: usize = 4096;

/// Each core's stack pointer in an `info registers -a` answer, under the
/// `CPU#n` header the monitor gives it, as each target's monitor spells it:
/// x86_64's `RSP=`, aarch64's `SP=` and riscv64's `x2/sp` column.
fn stack_pointers(registers: &str) -> Vec<(u32, u64)> {
    let mut found: Vec<(u32, u64)> = Vec::new();
    let mut cpu = None;
    for line in registers.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("CPU#") {
            let digits = rest.split(|c: char| !c.is_ascii_digit()).next();
            cpu = digits.and_then(|digits| digits.parse().ok());
            continue;
        }
        let Some(at) = cpu else { continue };
        if found.iter().any(|&(seen, _)| seen == at) {
            continue;
        }
        if let Some(sp) = stack_pointer_in(line) {
            found.push((at, sp));
        }
    }
    found
}

/// Where a fatal record says the failing code ran: its stack, and the CPU when
/// the record names it by the kernel's number, which is QEMU's vCPU index too.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct FaultSite {
    cpu: Option<u32>,
    sp: u64,
}

/// The stack a fatal record names — a fault's `fault_sp`, a corrupt stack's
/// `task_sp` — and the `cpu` it names.
fn fault_site(record: &str) -> Option<FaultSite> {
    let sp = ["fault_sp", "task_sp"]
        .into_iter()
        .find_map(|key| address_word(record_field(record, key)?.strip_prefix("0x")?))?;
    let cpu = record_field(record, "cpu").and_then(|digits| digits.parse().ok());
    Some(FaultSite { cpu, sp })
}

/// The value of the record's own `key`, never one a longer key ends with.
fn record_field<'r>(record: &'r str, key: &str) -> Option<&'r str> {
    record
        .split_whitespace()
        .find_map(|field| field.strip_prefix(key)?.strip_prefix('='))
}

/// The bytes an `x /Nxb` answer prints, in address order.
fn memory_bytes(answer: &str) -> Vec<u8> {
    answer
        .lines()
        .filter_map(|line| line.trim().split_once(':'))
        .filter(|(addr, _)| !addr.is_empty() && addr.chars().all(|c| c.is_ascii_hexdigit()))
        .flat_map(|(_, bytes)| {
            bytes
                .split_whitespace()
                .filter_map(|byte| u8::from_str_radix(byte.strip_prefix("0x")?, 16).ok())
        })
        .collect()
}

/// The stack pointer one register-dump line names, if it names one.
fn stack_pointer_in(line: &str) -> Option<u64> {
    for key in ["RSP=", "x2/sp"] {
        if let Some(at) = line.find(key) {
            return address_word(&line[at + key.len()..]);
        }
    }
    // aarch64's bare `SP=`, never the tail of another register's name.
    line.match_indices("SP=").find_map(|(at, key)| {
        let bare = line[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if bare {
            address_word(&line[at + key.len()..])
        } else {
            None
        }
    })
}

/// The sixteen-digit hexadecimal word `text` begins with, past any spaces.
fn address_word(text: &str) -> Option<u64> {
    let text = text.trim_start();
    let digits = text.get(..16)?;
    let whole = text[16..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_hexdigit());
    if whole && digits.chars().all(|c| c.is_ascii_hexdigit()) {
        u64::from_str_radix(digits, 16).ok()
    } else {
        None
    }
}

/// Most kernel-text addresses one CPU report names. A handful of vCPUs'
/// registers and stacks mention a few dozen distinct return addresses; this
/// bounds a report that somehow mentions far more.
const LEGEND_MAX_ENTRIES: usize = 256;

/// `st_info` symbol type for a data object (`STT_OBJECT`).
const STT_OBJECT: u8 = 1;

/// `st_info` symbol type for a function (`STT_FUNC`).
const STT_FUNC: u8 = 2;

/// Resolve the kernel-text addresses a monitor register dump mentions, so a
/// hang report names code instead of numbers.
///
/// Deliberately arch-neutral: rather than parse each target's register
/// format, it takes every address-width hexadecimal word in `report` and
/// keeps the ones landing inside a function the kernel ELF defines. That
/// resolves the program counter, but also the link register and any return
/// address the dump happens to show — usually what says *how* a core reached
/// where it stopped.
///
/// Best effort: a symbol-less ELF yields no legend rather than an error. The
/// verdict belongs to the run, never to this.
fn symbol_legend(functions: &[(u64, u64, &str)], reports: &[&str]) -> String {
    if functions.is_empty() {
        return String::new();
    }
    let mut resolved: BTreeMap<u64, String> = BTreeMap::new();
    for addr in reports.iter().flat_map(|report| hex_words(report)) {
        if resolved.len() >= LEGEND_MAX_ENTRIES {
            break;
        }
        if resolved.contains_key(&addr) {
            continue;
        }
        if let Some(named) = resolve_addr(functions, addr) {
            resolved.insert(addr, named);
        }
    }
    if resolved.is_empty() {
        return String::new();
    }
    let mut out = String::from("--- kernel text addresses named above ---\n");
    for (addr, name) in resolved {
        let _ = writeln!(out, "0x{addr:016x}  {name}");
    }
    out
}

/// Name `addr` as an offset into the function containing it, or [`None`]
/// when it lands in no function's extent.
///
/// `functions` must be sorted by start address ([`KernelSymbols`]).
fn resolve_addr(functions: &[(u64, u64, &str)], addr: u64) -> Option<String> {
    let index = match functions.binary_search_by_key(&addr, |(start, _, _)| *start) {
        Ok(exact) => exact,
        Err(0) => return None,
        Err(after) => after - 1,
    };
    let (start, size, name) = functions.get(index)?;
    (addr < start.saturating_add(*size)).then(|| format!("{name}+0x{:x}", addr - start))
}

/// What a kernel image's symbol tables give a CPU report: its sized
/// functions, sorted by address, and where its fatal latch keeps the cause.
#[derive(Debug, Default, Eq, PartialEq)]
struct KernelSymbols<'i> {
    functions: Vec<(u64, u64, &'i str)>,
    kept: Option<u64>,
}

impl<'i> KernelSymbols<'i> {
    /// Read `image`'s symbol tables, of which an image that is not ELF has
    /// none.
    fn read(image: &'i [u8]) -> Self {
        Self::from_defined(kernel_symbols(image))
    }

    /// Keep what a report can use of `symbols`, each a type, value, size and
    /// name. Only sized functions name code: a nearest-preceding-symbol guess
    /// would put a name on an address past the last function, and a report
    /// that invents a call site is worse than one that leaves the number
    /// alone.
    fn from_defined(symbols: impl IntoIterator<Item = (u8, u64, u64, &'i str)>) -> Self {
        let mut found = Self::default();
        for (kind, value, size, name) in symbols {
            match kind {
                _ if value == 0 => {}
                STT_FUNC if size != 0 => found.functions.push((value, size, name)),
                STT_OBJECT if found.kept.is_none() && name == KEPT_SYMBOL => {
                    found.kept = Some(value);
                }
                _ => {}
            }
        }
        found.functions.sort_unstable();
        found
    }
}

/// Each named symbol the kernel ELF's symbol tables define, as its type,
/// value, size and name.
fn kernel_symbols(image: &[u8]) -> impl Iterator<Item = (u8, u64, u64, &str)> {
    let view = ElfView::parse(image).ok();
    let sections = view.as_ref().map_or(0, |view| view.header().shnum);
    (0..sections)
        .filter_map(move |index| {
            let view = view.as_ref()?;
            let section = view.section(index).ok()?;
            (section.sh_type == SHT_SYMTAB)
                .then(|| view.symbol_table(index).ok())
                .flatten()
        })
        .flat_map(|table| {
            (0..table.len()).filter_map(move |at| {
                let symbol = table.symbol(at).ok()?;
                let name = table.name(&symbol).ok()?;
                Some((symbol.info & 0x0f, symbol.value, symbol.size, name))
            })
        })
}

/// Every address-width hexadecimal word in `text`, as a value.
///
/// A QEMU register dump writes them bare (`PC=0000000040444cd4`), so this
/// takes runs of 8 to 16 hex digits delimited by anything else — wide enough
/// to skip a field index or a small immediate, narrow enough to catch every
/// 32- and 64-bit register value.
fn hex_words(text: &str) -> Vec<u64> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    for (i, b) in bytes.iter().enumerate() {
        if b.is_ascii_hexdigit() {
            let _ = run_start.get_or_insert(i);
        } else if let Some(start) = run_start.take() {
            push_hex_word(&mut out, &bytes[start..i]);
        }
    }
    if let Some(start) = run_start {
        push_hex_word(&mut out, &bytes[start..]);
    }
    out
}

/// Decode one delimited run of hex digits, keeping only address-width ones.
fn push_hex_word(out: &mut Vec<u64>, word: &[u8]) {
    if !(8..=16).contains(&word.len()) {
        return;
    }
    if let Ok(text) = core::str::from_utf8(word) {
        if let Ok(value) = u64::from_str_radix(text, 16) {
            out.push(value);
        }
    }
}

/// The longest unix-socket path this host can bind, including its
/// terminating NUL.
///
/// A unix socket's address is a fixed `sun_path` array, not a heap string:
/// 108 bytes on Linux, 104 on macOS/BSD. Taking the smaller of the two makes
/// a path that passes here bindable on every host we build on, so a naming
/// mistake fails the same way everywhere instead of only on the tighter
/// platform. This is a bound the OS ABI dictates, not a capacity to grow.
const SOCKET_PATH_MAX: usize = 104;

/// A reserved path for a unix socket one QEMU run uses, removed when this is
/// dropped so a run leaves no stray socket behind.
///
/// Both of the run's socket kinds hold one: QEMU's monitor socket (which QEMU
/// itself creates, `server=on`) and each netstack wire's datagram pair. One
/// definition names them all and enforces the length bound in one place.
pub struct ReservedSocket {
    path: PathBuf,
}

impl ReservedSocket {
    /// Reserve a short, unique temp-directory path for one socket of this run,
    /// named `tairix-qemu-<role>-<pid>-<n>.sock`.
    ///
    /// `role` is a short fixed word naming the wire's end (`mon`, `net0q`,
    /// `net0p`, …). The process id and a monotonic counter make the path
    /// unique across concurrent runs both between processes and within one
    /// (the `cargo xtask` soak runs several guests at once).
    ///
    /// # The name must not carry the caller's identity
    ///
    /// A unix socket's address is a fixed `sun_path` array — 108 bytes on
    /// Linux, 104 on macOS — and the temp directory alone can consume half of
    /// it, since macOS hands out a 49-byte per-user directory. A name built
    /// from a test's package or binary name therefore overflows the bound on a
    /// perfectly ordinary host, and does so *deterministically for the
    /// longest-named tests only*, which reads like a mysterious per-test
    /// failure rather than the naming bug it is. The reserved name is a
    /// bounded constant shape instead, and a run's identity lives where it is
    /// actually useful for debugging: the `.pcap` capture and the serial log
    /// beside the kernel image.
    ///
    /// # Errors
    ///
    /// Fails closed with the measured length when even this shape cannot fit
    /// the bound, rather than deferring an opaque `bind` error to the caller.
    pub fn reserve(role: &str) -> Result<Self, String> {
        use std::sync::atomic::AtomicU64;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tairix-qemu-{role}-{}-{n}.sock",
            std::process::id()
        ));
        let len = path.as_os_str().len();
        if len >= SOCKET_PATH_MAX {
            return Err(format!(
                "socket path {} is {len} bytes, over the {SOCKET_PATH_MAX}-byte unix-socket limit \
                 (set TMPDIR to a shorter directory)",
                path.display()
            ));
        }
        Ok(Self { path })
    }

    /// The reserved path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ReservedSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The running background stdout drain of a spawned QEMU child: the
/// shared captured-serial buffer, the per-injection readiness flags, and
/// the drain thread's handle ([`spawn_serial_drain`]).
struct SerialDrain {
    /// Everything the guest has printed on serial so far.
    captured: Arc<Mutex<String>>,
    /// The readiness flags the drain raises.
    flags: ReadinessFlags,
    /// The first fatal record the guest wrote, if any.
    fatal: Arc<FatalWatch>,
    /// The drain thread, joined once the child has exited.
    reader: std::thread::JoinHandle<io::Result<()>>,
}

/// One readiness flag per requested injection, raised by the serial drain
/// once that injection's marker has appeared the required number of times.
/// Each list is index-aligned with its own in the [`Spec`].
struct ReadinessFlags {
    /// [`Spec::input_keyboard`]'s.
    key: Arc<AtomicBool>,
    /// [`Spec::input_typing`]'s.
    typing: Vec<Arc<AtomicBool>>,
    /// [`Spec::pointer_script`]'s.
    pointer: Vec<Arc<AtomicBool>>,
    /// [`Spec::screendumps`]'s.
    screendump: Vec<Arc<AtomicBool>>,
    /// [`Spec::monitor_commands`]'s.
    monitor: Vec<Arc<AtomicBool>>,
    /// [`Spec::success_witness`]'s.
    witness: Arc<AtomicBool>,
}

impl ReadinessFlags {
    fn new(spec: &Spec) -> Self {
        let lowered = |count: usize| -> Vec<Arc<AtomicBool>> {
            (0..count)
                .map(|_| Arc::new(AtomicBool::new(false)))
                .collect()
        };
        Self {
            key: Arc::new(AtomicBool::new(false)),
            typing: lowered(spec.input_typing.len()),
            pointer: lowered(spec.pointer_script.len()),
            screendump: lowered(spec.screendumps.len()),
            monitor: lowered(spec.monitor_commands.len()),
            witness: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Each marker the drain watches, the occurrences it needs and the flag
    /// it raises, in the order one chunk's flags are raised: every dump's
    /// before any input's.
    ///
    /// An input reads its own flag before the dump's
    /// ([`InjectionState::input_ready`]), so once it reads as ready, a dump
    /// keyed on the same marker reads as seen too. Raised the other way
    /// round, a drain descheduled between the two let the input change the
    /// frame the dump was keyed on.
    fn watch_list(&self, spec: &Spec) -> Vec<(String, u32, Arc<AtomicBool>)> {
        let watch = |marker: &str, occurrences: u32, seen: &Arc<AtomicBool>| {
            (marker.to_owned(), occurrences.max(1), Arc::clone(seen))
        };
        let dumps = spec.screendumps.iter().zip(&self.screendump);
        let typing = spec.input_typing.iter().zip(&self.typing);
        let pointer = spec.pointer_script.iter().zip(&self.pointer);
        let monitor = spec.monitor_commands.iter().zip(&self.monitor);
        dumps
            .map(|(d, seen)| watch(&d.ready_marker, d.ready_occurrences, seen))
            .chain(
                spec.input_keyboard
                    .iter()
                    .map(|k| watch(&k.ready_marker, k.ready_occurrences, &self.key)),
            )
            .chain(typing.map(|(t, seen)| watch(&t.ready_marker, t.ready_occurrences, seen)))
            .chain(pointer.map(|(p, seen)| watch(&p.ready_marker, p.ready_occurrences, seen)))
            .chain(monitor.map(|(m, seen)| watch(&m.ready_marker, m.ready_occurrences, seen)))
            .chain(
                spec.success_witness
                    .iter()
                    .map(|witness| watch(witness, 1, &self.witness)),
            )
            .collect()
    }

    /// The borrowed view [`InjectionState::drive`] consults.
    fn markers(&self) -> InjectionMarkers<'_> {
        InjectionMarkers {
            key: &self.key,
            typing: &self.typing,
            pointer: &self.pointer,
            screendump: &self.screendump,
            monitor: &self.monitor,
        }
    }
}

/// Watches the serial stream for the record a fatal kernel report ends with
/// ([`tairix_arch_api::fatal`]): the diagnostic line whose `id=` token names
/// one of [`FATAL_RECORDS`].
///
/// The drain offers it each line as the line completes, so every line is
/// looked at once however long the run; the first record is kept.
struct FatalWatch {
    /// The records' `id=` tokens, as they follow the level tag.
    needles: [String; FATAL_RECORDS.len()],
    record: std::sync::OnceLock<String>,
}

impl FatalWatch {
    fn new() -> Self {
        Self {
            needles: FATAL_RECORDS.map(|record| format!("] id={} ", record.id.0)),
            record: std::sync::OnceLock::new(),
        }
    }

    /// Keep `line` if it is the first fatal record offered.
    fn offer(&self, line: &str) {
        if self.record.get().is_none() && self.needles.iter().any(|needle| line.contains(needle)) {
            let _ = self.record.set(line.trim_end_matches('\r').to_owned());
        }
    }

    /// The first fatal record seen, if the guest wrote one.
    fn record(&self) -> Option<&str> {
        self.record.get().map(String::as_str)
    }
}

/// Start the background stdout drain for a spawned QEMU child.
///
/// Draining on a background thread serves two needs: a chatty guest must
/// not deadlock on a full stdout pipe while the caller polls, and the
/// key injector needs to watch the serial stream for its readiness
/// marker as it arrives rather than only after exit. The drain thread
/// flips the flag once the marker has appeared the required number of
/// times ([`KeyInjection::ready_occurrences`]). The serial-input script
/// instead matches against the captured log in the caller's poll loop,
/// because its markers are ordered and positional (each anchors past the
/// previous step's match).
fn spawn_serial_drain(child: &mut Child, spec: &Spec) -> SerialDrain {
    let captured = Arc::new(Mutex::new(String::new()));
    let flags = ReadinessFlags::new(spec);
    let fatal = Arc::new(FatalWatch::new());
    let reader = {
        let captured = Arc::clone(&captured);
        let fatal = Arc::clone(&fatal);
        let stdout = child.stdout.take();
        let markers = flags.watch_list(spec);
        std::thread::spawn(move || drain_stream(stdout, &captured, &markers, Some(&fatal)))
    };
    SerialDrain {
        captured,
        flags,
        fatal,
        reader,
    }
}

/// Read one of QEMU's output pipes to EOF, appending every chunk to
/// `captured` and raising each marker's flag once its substring has
/// appeared the required number of times in the stream so far. A chunk's
/// flags are raised in `markers`' order, which
/// [`ReadinessFlags::watch_list`] relies on.
/// An interrupted read is retried. Any other read error is returned to
/// [`supervise`], which fails the run rather than silently losing the serial
/// channel and waiting for an unrelated guest timeout.
///
/// Used for both stdout (serial, with the key/serial-injection readiness
/// markers) and stderr (QEMU's own diagnostics, marker-free), so the two
/// pipes share one drain loop. Draining stderr is not
/// optional cosmetics: QEMU prints startup failures — e.g. a corrupted
/// pflash store: `pflash … has invalid size 0` — to stderr and exits
/// status 1, and a piped-but-unread stderr both loses that diagnostic and
/// can deadlock QEMU once the 64 KiB pipe buffer fills.
fn drain_stream(
    stream: Option<impl Read>,
    captured: &Mutex<String>,
    markers: &[(String, u32, Arc<AtomicBool>)],
    fatal: Option<&FatalWatch>,
) -> io::Result<()> {
    let Some(mut r) = stream else { return Ok(()) };
    let mut buf = [0u8; 4096];
    // Where the text no line boundary has closed yet begins.
    let mut unscanned = captured
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let mut progress = vec![MarkerProgress::default(); markers.len()];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
            Ok(n) => {
                let chunk = String::from_utf8_lossy(&buf[..n]);
                let mut guard = captured
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.push_str(&chunk);
                for ((marker, needed, seen), progress) in markers.iter().zip(&mut progress) {
                    if !seen.load(Ordering::Acquire) {
                        progress.advance(&guard, marker);
                        if progress.found >= *needed as usize {
                            seen.store(true, Ordering::Release);
                        }
                    }
                }
                if let Some(watch) = fatal {
                    let open = &guard[unscanned..];
                    if let Some(end) = open.rfind('\n') {
                        open[..end].split('\n').for_each(|line| watch.offer(line));
                        unscanned += end + 1;
                    }
                }
            }
        }
    }
}

/// How far one readiness marker's count has read the captured log.
///
/// The count is the log's own left-to-right, non-overlapping one, taken a pass
/// at a time: each pass resumes past the last match, and no earlier than a
/// match could still begin that reaches text the last pass had not read. Every
/// byte is therefore examined a bounded number of times however long the log
/// grows, where re-counting the whole log per read made a marker that never
/// arrives quadratic in the transcript's length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MarkerProgress {
    found: usize,
    resume: usize,
}

impl MarkerProgress {
    /// Count the occurrences of `marker` in `log` the last pass could not see.
    fn advance(&mut self, log: &str, marker: &str) {
        // Every position matches an empty marker, so it is already present.
        if marker.is_empty() {
            self.found = usize::MAX;
            return;
        }
        while let Some(at) = log[self.resume..].find(marker) {
            self.found += 1;
            self.resume += at + marker.len();
        }
        let mut earliest = log.len().saturating_sub(marker.len() - 1);
        while !log.is_char_boundary(earliest) {
            earliest -= 1;
        }
        self.resume = self.resume.max(earliest);
    }
}

/// Join a finished output-drain thread, distinguishing clean EOF from a
/// fail-loud read or panic diagnostic.
fn completed_drain_result(
    reader: &mut Option<std::thread::JoinHandle<io::Result<()>>>,
    channel: &str,
) -> Option<Result<(), String>> {
    if !reader
        .as_ref()
        .is_some_and(std::thread::JoinHandle::is_finished)
    {
        return None;
    }
    let handle = reader.take()?;
    Some(drain_join_result(handle.join(), channel))
}

/// Join an output drain after QEMU has exited, preserving read and panic
/// failures as harness diagnostics.
fn finish_drain(
    reader: Option<std::thread::JoinHandle<io::Result<()>>>,
    channel: &str,
) -> Option<String> {
    let handle = reader?;
    drain_join_result(handle.join(), channel).err()
}

/// Decode one joined output-drain result without conflating clean EOF, read
/// failure, and thread panic.
fn drain_join_result(
    joined: std::thread::Result<io::Result<()>>,
    channel: &str,
) -> Result<(), String> {
    match joined {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(format!("{channel} drain failed: {e}")),
        Err(_) => Err(format!("{channel} drain thread panicked")),
    }
}

/// The QEMU `QKeyCode` (or `shift-` combination) that types `c`.
///
/// Covers the full printable-ASCII set on the default (US) keymap QEMU
/// translates `sendkey` names through, plus `\n` (`ret`), `\t` (`tab`),
/// and the `\u{3}` ETX byte as the `ctrl-c` chord (so a script can type a
/// job-control interrupt at the seat keyboard; the guest terminal encodes
/// the resulting Ctrl-C key event back to the `0x03` byte). Every other
/// character is refused with an error naming it — the run then fails
/// rather than silently typing a corrupted script (fail closed, never a
/// skipped or guessed key).
fn qkeycode_for(c: char) -> Result<String, String> {
    // The base (unshifted) names for the non-alphanumeric keys.
    let plain = |name: &str| Ok(name.to_string());
    let shifted = |name: &str| Ok(format!("shift-{name}"));
    match c {
        'a'..='z' | '0'..='9' => Ok(c.to_string()),
        'A'..='Z' => Ok(format!("shift-{}", c.to_ascii_lowercase())),
        '\n' => plain("ret"),
        '\t' => plain("tab"),
        // The ETX control byte types the Ctrl-C chord: QEMU emits the
        // ctrl-down, c-down, c-up, ctrl-up scancodes, so the guest sees
        // `c` pressed with Ctrl held (a modifier-only edge produces no key
        // record — the chord is one delivered key press/release pair).
        '\u{3}' => plain("ctrl-c"),
        ' ' => plain("spc"),
        '-' => plain("minus"),
        '=' => plain("equal"),
        '[' => plain("bracket_left"),
        ']' => plain("bracket_right"),
        ';' => plain("semicolon"),
        '\'' => plain("apostrophe"),
        '`' => plain("grave_accent"),
        '\\' => plain("backslash"),
        ',' => plain("comma"),
        '.' => plain("dot"),
        '/' => plain("slash"),
        '!' => shifted("1"),
        '@' => shifted("2"),
        '#' => shifted("3"),
        '$' => shifted("4"),
        '%' => shifted("5"),
        '^' => shifted("6"),
        '&' => shifted("7"),
        '*' => shifted("8"),
        '(' => shifted("9"),
        ')' => shifted("0"),
        '_' => shifted("minus"),
        '+' => shifted("equal"),
        '{' => shifted("bracket_left"),
        '}' => shifted("bracket_right"),
        ':' => shifted("semicolon"),
        '"' => shifted("apostrophe"),
        '~' => shifted("grave_accent"),
        '|' => shifted("backslash"),
        '<' => shifted("comma"),
        '>' => shifted("dot"),
        '?' => shifted("slash"),
        other => Err(format!("no QKeyCode mapping for character {other:?}")),
    }
}

/// The one-shot marker-gated monitor injections [`supervise`] drives on
/// every poll tick: whether each requested injection has been sent, and
/// the **single** still-open monitor connection every injection shares.
/// One connection, deliberately: QEMU's monitor chardev socket serves
/// one client at a time, so a second connection while the first is held
/// open would sit unaccepted in the listen backlog and its command would
/// silently never be processed — and the readline monitor discards a
/// command if the peer disconnects before processing it, so the one
/// stream is opened on the first send and held for the rest of the run.
struct InjectionState {
    key_sent: bool,
    /// The pointer-script step to send next (`pointer_script.len()` once
    /// every step was sent, or when no script was requested).
    pointer_step: usize,
    /// The pointer buttons currently held down, as the HMP `mouse_button`
    /// state mask — tracked so a press adds its bit and a release removes
    /// only its own, exactly as a physical mouse would report.
    pointer_button_mask: u32,
    /// The typed-text step currently being typed (`input_typing.len()`
    /// once every step finished, or when no typing was requested).
    typed_step: usize,
    /// Characters of the current step already sent.
    typed_in_step: usize,
    /// The earliest instant the next typed key may be sent — the pacing
    /// that keeps every press/release pair distinct on the device.
    next_typed_key_at: Instant,
    /// The screendump to take next (`screendumps.len()` once every dump
    /// verified, or when none was requested).
    dump_step: usize,
    /// Progress of the current ([`Self::dump_step`]) screendump.
    dump_state: DumpState,
    /// The raw monitor command to send next (`monitor_commands.len()`
    /// once every command was sent, or when none was requested).
    monitor_step: usize,
    conn: Option<MonitorConn>,
    /// The touchscreen's control monitor, when the run attaches one.
    touchscreen: Option<TouchScreen>,
    /// The VNC server the screen is read through, where OpenGL draws it and
    /// the monitor finds no surface to dump.
    viewer: Option<ReservedSocket>,
}

/// The control monitor a run's taps are sent over: the socket QEMU serves
/// it on, the connection the first tap opens, and the contact the next tap
/// is.
struct TouchScreen {
    socket: ReservedSocket,
    qmp: Option<qmp::Qmp>,
    next_contact: u16,
}

impl TouchScreen {
    fn new(socket: ReservedSocket) -> Self {
        Self {
            socket,
            qmp: None,
            next_contact: 0,
        }
    }

    /// Touch (`x`, `y`) and lift, each contact its own tracking id as a
    /// finger's is.
    fn tap(&mut self, x: u32, y: u32) -> io::Result<()> {
        let qmp = match self.qmp.take() {
            Some(qmp) => qmp,
            None => qmp::Qmp::connect(self.socket.path())?,
        };
        let qmp = self.qmp.insert(qmp);
        let contact = self.next_contact;
        self.next_contact = contact.wrapping_add(1);
        for command in qmp::tap_commands(x, y, contact) {
            qmp.execute(&command)?;
        }
        Ok(())
    }
}

/// Progress of the current screendump, in order: the command has not been
/// sent, it has been sent but the file has not yet parsed completely, and
/// the dumped image has been read back and fully parsed — at which point
/// the cursor advances to the next requested dump. A pending (sent but
/// unverified) dump holds every still-unsent pointer step back.
enum DumpState {
    NotSent,
    Sent,
    /// It is being read through the run's VNC server into its file.
    Viewed(std::thread::JoinHandle<io::Result<()>>),
}

/// Read the screen the VNC server at `viewer` shows into the file at `to`, off the
/// loop that watches the guest.
fn view(viewer: &Path, to: &Path) -> std::thread::JoinHandle<io::Result<()>> {
    let (viewer, to) = (viewer.to_owned(), to.to_owned());
    std::thread::spawn(move || std::fs::write(to, vnc::screen(&viewer)?.to_ppm()))
}

/// Milliseconds a typed key is held down (`sendkey <key> <hold>`).
const TYPED_KEY_HOLD_MS: u32 = 40;

/// Minimum interval between consecutive typed keys. Strictly longer than
/// [`TYPED_KEY_HOLD_MS`], so each key's release lands before the next
/// press — a repeated character ("tt") is two clean edges, never a
/// redundant press the device would coalesce.
const TYPED_KEY_INTERVAL: Duration = Duration::from_millis(80);

/// The per-injection readiness flags [`InjectionState::drive`] consults on
/// each poll tick, one slice per injection kind. Bundled into one borrow so
/// `drive` takes the markers as a single argument rather than five, keeping
/// its signature honest as injection kinds are added.
struct InjectionMarkers<'a> {
    /// The key-injection readiness flag ([`Spec::input_keyboard`]).
    key: &'a AtomicBool,
    /// Per typed-text-step flags ([`Spec::input_typing`]).
    typing: &'a [Arc<AtomicBool>],
    /// Per pointer-step flags ([`Spec::pointer_script`]).
    pointer: &'a [Arc<AtomicBool>],
    /// Per screendump flags ([`Spec::screendumps`]).
    screendump: &'a [Arc<AtomicBool>],
    /// Per monitor-command flags ([`Spec::monitor_commands`]).
    monitor: &'a [Arc<AtomicBool>],
}

impl InjectionState {
    /// Each cursor starts "done" only through its list being empty, so
    /// [`Self::drive`] only ever acts on requested injections.
    fn new(spec: &Spec, Servers { control, viewer }: Servers) -> Self {
        Self {
            key_sent: spec.input_keyboard.is_none(),
            pointer_step: 0,
            pointer_button_mask: 0,
            typed_step: 0,
            typed_in_step: 0,
            next_typed_key_at: Instant::now(),
            dump_step: 0,
            dump_state: DumpState::NotSent,
            monitor_step: 0,
            conn: None,
            touchscreen: control.map(TouchScreen::new),
            viewer,
        }
    }

    /// `true` once every requested pointer step has been sent — or, for a
    /// bounded script ([`Spec::with_bounded_pointer_script`]), once it has
    /// sent at least one.
    fn pointer_done(&self, spec: &Spec) -> bool {
        if spec.bounded_pointer_script {
            return spec.pointer_script.is_empty() || self.pointer_step > 0;
        }
        self.pointer_step >= spec.pointer_script.len()
    }

    /// Where every ordered injection script that has not finished stands —
    /// the step its cursor is on and how often `log` holds that step's marker
    /// — or `None` when every requested injection finished.
    ///
    /// [`exit_reason`] fails the run on a `Some`, so a vertical whose
    /// device-driven exchange never happened cannot pass on the guest's own
    /// exit status alone; a run cut short at a deadline reports it, so a
    /// stalled choreography names the step it stalled at.
    fn incomplete_report(&self, spec: &Spec, log: &str) -> Option<String> {
        let gate = |marker: &str, needed: u32| {
            let mut seen = MarkerProgress::default();
            seen.advance(log, marker);
            format!(
                "its marker {marker:?} seen {} of {needed} times",
                seen.found
            )
        };
        let mut pending = Vec::new();
        if let Some(step) = spec
            .pointer_script
            .get(self.pointer_step)
            .filter(|_| !self.pointer_done(spec))
        {
            pending.push(format!(
                "pointer step {} of {} unsent, {}",
                self.pointer_step + 1,
                spec.pointer_script.len(),
                gate(&step.ready_marker, step.ready_occurrences),
            ));
        }
        if let Some(step) = spec.input_typing.get(self.typed_step) {
            pending.push(format!(
                "typed step {} of {} has {} of {} keys sent, {}",
                self.typed_step + 1,
                spec.input_typing.len(),
                self.typed_in_step,
                step.keys.len(),
                gate(&step.ready_marker, step.ready_occurrences),
            ));
        }
        if let Some(dump) = spec.screendumps.get(self.dump_step) {
            let taken = match self.dump_state {
                DumpState::NotSent => "not taken",
                DumpState::Sent | DumpState::Viewed(_) => "taken but its image is not yet complete",
            };
            pending.push(format!(
                "screendump {} of {} {taken}, {}",
                self.dump_step + 1,
                spec.screendumps.len(),
                gate(&dump.ready_marker, dump.ready_occurrences),
            ));
        }
        if let Some(command) = spec.monitor_commands.get(self.monitor_step) {
            pending.push(format!(
                "monitor command {} of {} unsent, {}",
                self.monitor_step + 1,
                spec.monitor_commands.len(),
                gate(&command.ready_marker, command.ready_occurrences),
            ));
        }
        (!pending.is_empty())
            .then(|| format!("injection script incomplete: {}", pending.join("; ")))
    }

    /// Take the next requested dump once its marker has appeared, and pass on to the
    /// one after once it holds a whole image.
    ///
    /// # Errors
    ///
    /// The failing dump's message; the caller kills the child.
    fn drive_screendumps(
        &mut self,
        spec: &Spec,
        monitor: Option<&ReservedSocket>,
        dump_seen: &[Arc<AtomicBool>],
    ) -> Result<(), String> {
        let Some(dump) = spec.screendumps.get(self.dump_step) else {
            return Ok(());
        };
        let dump_seen = dump_seen
            .get(self.dump_step)
            .is_some_and(|seen| seen.load(Ordering::Acquire));
        if dump_seen && matches!(self.dump_state, DumpState::NotSent) {
            self.dump_state = if let Some(viewer) = &self.viewer {
                DumpState::Viewed(view(viewer.path(), &dump.path))
            } else {
                let command = spec.devices.display.screendump(&dump.path);
                self.send(monitor, "screendump", &command)?;
                DumpState::Sent
            };
        }
        // QEMU writes the PPM inside the monitor command, but the
        // write races this poll loop: the dump is trusted only once
        // the file on disk parses as a complete image. Until then any
        // still-unsent pointer step — and every later dump — stays
        // held back, so a dump can never capture a frame its script
        // position has already moved past.
        let whole = match std::mem::replace(&mut self.dump_state, DumpState::NotSent) {
            DumpState::NotSent => false,
            DumpState::Viewed(viewing) if viewing.is_finished() => {
                let read = viewing.join().unwrap_or_else(|_| {
                    Err(io::Error::other("the thread reading the screen panicked"))
                });
                read.map_err(|e| format!("screendump over VNC failed: {e}"))?;
                true
            }
            DumpState::Sent
                if std::fs::read(&dump.path)
                    .is_ok_and(|bytes| screendump::parse_ppm(&bytes).is_ok()) =>
            {
                true
            }
            waiting => {
                self.dump_state = waiting;
                false
            }
        };
        self.dump_step += usize::from(whole);
        Ok(())
    }

    /// Send the next raw monitor command if its readiness marker has
    /// appeared: strictly in order, at most one per tick so a burst arrives
    /// as distinct monitor lines.
    ///
    /// # Errors
    ///
    /// The failing command's message; the caller kills the child.
    fn drive_monitor_commands(
        &mut self,
        spec: &Spec,
        monitor: Option<&ReservedSocket>,
        monitor_seen: &[Arc<AtomicBool>],
    ) -> Result<(), String> {
        if let Some(command) = spec.monitor_commands.get(self.monitor_step) {
            let step_seen = monitor_seen
                .get(self.monitor_step)
                .is_some_and(|seen| seen.load(Ordering::Acquire));
            if step_seen {
                self.send(monitor, "monitor-command", &command.command)?;
                self.monitor_step += 1;
            }
        }
        Ok(())
    }

    /// Send whichever requested injections have just become ready.
    ///
    /// # Errors
    ///
    /// Returns the failing injection's message; the caller kills the
    /// child and fails the run with it.
    fn drive(
        &mut self,
        spec: &Spec,
        monitor: Option<&ReservedSocket>,
        markers: &InjectionMarkers<'_>,
    ) -> Result<(), String> {
        if let Some(injection) = &spec.input_keyboard {
            if !self.key_sent && markers.key.load(Ordering::Acquire) {
                self.send(monitor, "key", &format!("sendkey {}", injection.key))?;
                self.key_sent = true;
            }
        }
        self.drive_monitor_commands(spec, monitor, markers.monitor)?;
        if let Some(typing) = spec.input_typing.get(self.typed_step) {
            // Steps run strictly in order, each gated on its own marker and
            // held while a dump keyed earlier is still being taken, since a
            // key can change the screen as surely as a click; within a step
            // the keys are paced — at most one per call, and only once the
            // previous key's hold has fully elapsed — so repeated characters
            // arrive as distinct press/release edges.
            if self.input_ready(markers.typing.get(self.typed_step), spec, markers)
                && Instant::now() >= self.next_typed_key_at
            {
                if let Some(key) = typing.keys.key(self.typed_in_step) {
                    let key = key.map_err(|e| format!("typed-text injection failed: {e}"))?;
                    self.send(
                        monitor,
                        "typed-text",
                        &format!("sendkey {key} {TYPED_KEY_HOLD_MS}"),
                    )?;
                    self.typed_in_step += 1;
                    self.next_typed_key_at = Instant::now() + TYPED_KEY_INTERVAL;
                    // A fully-typed step advances immediately so an
                    // already-seen next marker starts the next step on
                    // the following tick.
                    if self.typed_in_step >= typing.keys.len() {
                        self.typed_step += 1;
                        self.typed_in_step = 0;
                    }
                } else {
                    // An empty step is complete the moment its marker is
                    // seen (nothing to type).
                    self.typed_step += 1;
                    self.typed_in_step = 0;
                }
            }
        }
        self.drive_screendumps(spec, monitor, markers.screendump)?;
        // A pointer step fires strictly in script order, once its own
        // marker was seen and no earlier-requested dump is pending: a dump
        // whose marker has appeared must hold the pixels it was keyed on
        // before any further injection can change the screen. At most one
        // *step* per poll tick, so a motion is processed before whatever
        // follows it lands at the new position; a `Click` step sends both of
        // its mask changes in that one tick, because a click is one gesture.
        if let Some(step) = spec.pointer_script.get(self.pointer_step) {
            if self.input_ready(markers.pointer.get(self.pointer_step), spec, markers) {
                match step.action {
                    PointerAction::Move { dx, dy } => {
                        self.send(monitor, "pointer", &format!("mouse_move {dx} {dy}"))?;
                    }
                    PointerAction::Press(button) => {
                        self.pointer_button_mask |= button.mask_bit();
                        self.send_button_mask(monitor)?;
                    }
                    PointerAction::Release(button) => {
                        self.pointer_button_mask &= !button.mask_bit();
                        self.send_button_mask(monitor)?;
                    }
                    PointerAction::Click(button) => {
                        self.pointer_button_mask |= button.mask_bit();
                        self.send_button_mask(monitor)?;
                        self.pointer_button_mask &= !button.mask_bit();
                        self.send_button_mask(monitor)?;
                    }
                    PointerAction::Wheel(turn) => {
                        self.send(monitor, "pointer", &format!("mouse_move 0 0 {}", turn.dz()))?;
                    }
                    PointerAction::Tap { x, y } => {
                        let screen = self
                            .touchscreen
                            .as_mut()
                            .ok_or("touch injection failed: no touchscreen attached")?;
                        screen
                            .tap(x, y)
                            .map_err(|e| format!("touch injection failed: {e}"))?;
                    }
                }
                self.pointer_step += 1;
            }
        }
        Ok(())
    }

    /// Whether an input step whose readiness flag is `own` may fire: its
    /// marker seen, and no dump whose marker has appeared still pending.
    ///
    /// `own` is read first. The drain raises a chunk's dump flags before its
    /// input flags ([`ReadinessFlags::watch_list`]), so an input read as ready
    /// finds a dump keyed on the same marker seen as well; read the other way
    /// round, the dump's flag could be raised between the two loads.
    fn input_ready(
        &self,
        own: Option<&Arc<AtomicBool>>,
        spec: &Spec,
        markers: &InjectionMarkers<'_>,
    ) -> bool {
        own.is_some_and(|seen| seen.load(Ordering::Acquire)) && !self.dump_pending(spec, markers)
    }

    /// Whether a dump whose marker has appeared is still waiting to be taken
    /// and verified, which holds every further injection back so the dump
    /// captures the frame it was keyed on.
    fn dump_pending(&self, spec: &Spec, markers: &InjectionMarkers<'_>) -> bool {
        self.dump_step < spec.screendumps.len()
            && markers
                .screendump
                .get(self.dump_step)
                .is_some_and(|seen| seen.load(Ordering::Acquire))
    }

    /// Send the tracked button-state mask as a `mouse_button` command.
    ///
    /// # Errors
    ///
    /// The failing injection's message, as [`send`](Self::send) reports it.
    fn send_button_mask(&mut self, monitor: Option<&ReservedSocket>) -> Result<(), String> {
        let command = format!("mouse_button {}", self.pointer_button_mask);
        self.send(monitor, "pointer", &command)
    }

    /// Send one injection over the shared monitor connection, opening it on
    /// the first send.
    ///
    /// # Errors
    ///
    /// Returns the failing injection's message (`what` names it).
    fn send(
        &mut self,
        monitor: Option<&ReservedSocket>,
        what: &str,
        command: &str,
    ) -> Result<(), String> {
        self.connected(monitor)
            .and_then(|conn| conn.send(command))
            .map_err(|e| format!("{what} injection failed: {e}"))
    }

    /// The run's one monitor connection, opened on first use.
    fn connected(&mut self, monitor: Option<&ReservedSocket>) -> io::Result<&mut MonitorConn> {
        let conn = self.conn.take().map_or_else(
            || {
                // Every run attaches a monitor, so this is unreachable in a
                // real run; refuse rather than panic if one ever is not.
                let mon = monitor.ok_or_else(|| io::Error::other("no monitor attached"))?;
                MonitorConn::connect(mon.path())
            },
            Ok,
        )?;
        Ok(self.conn.insert(conn))
    }

    /// Read every vCPU's register file and stack off the QEMU monitor, for
    /// a run that is about to be killed as hung or that ended in a fatal
    /// record.
    ///
    /// A report that cannot say what the guest's CPUs were doing forces a
    /// re-run to learn anything, and a re-run is precisely how a failure must
    /// *not* be diagnosed. Each core's registers and stack hold the frames that
    /// brought it where it stopped, which [`symbol_legend`] names: every core
    /// in the idle wait-for-interrupt means nothing was runnable, whereas a
    /// core in a loop with interrupts masked is a spin.
    ///
    /// The guest is stopped first, so every core's registers and stack are one
    /// instant's. `fault` is where a fatal record says the failing code ran,
    /// whose stack is read too: the report's own frames lie between it and
    /// where the core halted, and can bury it past the halted core's stack
    /// read. The cause the kernel's fatal latch kept is read last, for a report
    /// that never reached the console.
    ///
    /// Best effort and bounded by [`MONITOR_READ_BUDGET`]: a monitor that
    /// cannot be reached, or a QEMU already gone, yields the reason *as* the
    /// report. The verdict is the run's, never this call's.
    fn cpu_report(
        &mut self,
        monitor: Option<&ReservedSocket>,
        kernel: &Path,
        fault: Option<FaultSite>,
    ) -> CpuState {
        let deadline = Instant::now() + MONITOR_READ_BUDGET;
        let conn = match self.connected(monitor) {
            Ok(conn) => conn,
            Err(e) => return CpuState::unavailable(format!("unavailable: {e}\n")),
        };
        let mut summary = match conn.ask(&["stop", "info cpus", "info registers -a"], deadline) {
            Ok(replies) => replies.concat(),
            Err(reason) => return CpuState::unavailable(reason),
        };
        let mut stacks = String::new();
        for (cpu, sp) in stack_pointers(&summary) {
            conn.dump_stack(
                &mut stacks,
                Some(cpu),
                sp,
                &format!("CPU#{cpu} stack"),
                deadline,
            );
        }
        let fault_cpu = fault.and_then(|site| site.cpu);
        if let Some(site) = fault {
            conn.dump_stack(
                &mut stacks,
                fault_cpu,
                site.sp,
                "the faulting stack",
                deadline,
            );
        }
        if let Ok(image) = std::fs::read(kernel) {
            let symbols = KernelSymbols::read(&image);
            if let Some(addr) = symbols.kept {
                summary.push_str(&conn.kept_cause(addr, fault_cpu, deadline));
            }
            summary.push_str(&symbol_legend(&symbols.functions, &[&summary, &stacks]));
        }
        CpuState { summary, stacks }
    }
}

/// Bound each read of `stream` to `wait`, and say whether a read may wait at
/// all: where the socket refuses the bound as invalid — macOS refuses any on
/// a socket its peer has shut both ways — reads take only what has already
/// arrived, so none can outlast a deadline.
///
/// # Errors
///
/// Any other failure to bound the reads, or to set the blocking mode.
pub(crate) fn bound_reads(stream: &UnixStream, wait: Duration) -> io::Result<bool> {
    let waits = match stream.set_read_timeout(Some(wait)) {
        Ok(()) => true,
        Err(refused) if refused.kind() == io::ErrorKind::InvalidInput => false,
        Err(e) => return Err(e),
    };
    stream.set_nonblocking(!waits)?;
    Ok(waits)
}

/// The run's one connection to QEMU's human monitor, and where its replies
/// stand. The monitor echoes each command, prints its reply, then a prompt,
/// as it prints one when a connection opens, so a reply ends at its prompt.
struct MonitorConn {
    stream: UnixStream,
    /// Prompts still to come: the banner's, and one per command sent.
    owed: usize,
    scan: PromptScan,
    /// Longest one read of a reply waits.
    read_slice: Duration,
}

/// Why a read of the monitor's owed replies stopped short of them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cut {
    /// The monitor closed.
    Closed,
    /// The report's deadline passed.
    Late,
    /// The reply outgrew [`MONITOR_READ_MAX_BYTES`].
    Full,
    /// The read failed.
    Failed,
}

impl fmt::Display for Cut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "the monitor closed",
            Self::Late => "the monitor did not answer in time",
            Self::Full => "the reply outgrew the bound",
            Self::Failed => "the read failed",
        })
    }
}

impl MonitorConn {
    fn connect(path: &Path) -> io::Result<Self> {
        Ok(Self {
            stream: UnixStream::connect(path)?,
            owed: 1,
            scan: PromptScan::default(),
            read_slice: MONITOR_READ_SLICE,
        })
    }

    /// Send an injection, then drop whatever replies have already arrived: an
    /// injection's echo is never read for itself, and left to pile up it would
    /// stand between the next reply that is and its reader.
    fn send(&mut self, command: &str) -> io::Result<()> {
        self.write(command)?;
        self.discard_arrived();
        Ok(())
    }

    fn write(&mut self, command: &str) -> io::Result<()> {
        self.stream.write_all(format!("{command}\n").as_bytes())?;
        self.stream.flush()?;
        self.owed += 1;
        Ok(())
    }

    /// Read without waiting until nothing more has arrived.
    fn discard_arrived(&mut self) {
        if self.stream.set_nonblocking(true).is_err() {
            return;
        }
        let mut chunk = [0u8; 4096];
        while self.owed > 0 {
            match self.stream.read(&mut chunk) {
                Ok(n) if n > 0 => {
                    self.owed = self.owed.saturating_sub(self.scan.count(&chunk[..n]));
                }
                _ => break,
            }
        }
        let _ = self.stream.set_nonblocking(false);
    }

    /// Send `commands` and return each one's reply, in order: what it printed
    /// after the echo of its own line. A reply cut short — by the deadline, the
    /// bound, or the monitor going — is the last returned, and says so.
    ///
    /// # Errors
    ///
    /// Why there is no reply at all.
    fn ask(&mut self, commands: &[&str], deadline: Instant) -> Result<Vec<String>, String> {
        let waits = bound_reads(&self.stream, self.read_slice)
            .map_err(|e| format!("unavailable: {e}\n"))?;
        // What earlier commands still owe goes first, so what follows answers
        // these alone.
        self.read_owed(deadline, waits, None)
            .map_err(|cut| format!("unavailable: {cut}\n"))?;
        for command in commands {
            self.write(command)
                .map_err(|e| format!("unavailable: {e}\n"))?;
        }
        let mut raw = Vec::new();
        let read = self.read_owed(deadline, waits, Some(&mut raw));
        if let (Err(cut), true) = (read, raw.is_empty()) {
            return Err(format!("unavailable: {cut}\n"));
        }
        let text = String::from_utf8_lossy(&raw).replace('\r', "");
        let mut parts: Vec<&str> = text.split(MONITOR_PROMPT).collect();
        let unfinished = parts.pop().unwrap_or_default();
        let mut replies: Vec<String> = parts.into_iter().map(printed).collect();
        if let Err(cut) = read {
            replies.push(format!(
                "{}--- the reply was cut short: {cut} ---\n",
                printed(unfinished)
            ));
        }
        Ok(replies)
    }

    /// Read until every owed prompt has arrived, keeping what is read in
    /// `keep`; each read waits a slice for more when `waits`, else none.
    fn read_owed(
        &mut self,
        deadline: Instant,
        waits: bool,
        mut keep: Option<&mut Vec<u8>>,
    ) -> Result<(), Cut> {
        let mut chunk = [0u8; 4096];
        while self.owed > 0 {
            if Instant::now() >= deadline {
                return Err(Cut::Late);
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(Cut::Closed),
                Ok(n) => {
                    let read = &chunk[..n];
                    self.owed = self.owed.saturating_sub(self.scan.count(read));
                    if let Some(keep) = keep.as_deref_mut() {
                        keep.extend_from_slice(read);
                        if self.owed > 0 && keep.len() >= MONITOR_READ_MAX_BYTES {
                            return Err(Cut::Full);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    // Nothing arrived in the slice: the reply is still coming,
                    // and may be waited for only where a read is bounded.
                    if !waits {
                        return Err(Cut::Late);
                    }
                }
                Err(_) => return Err(Cut::Failed),
            }
        }
        Ok(())
    }

    /// `command`'s reply, with `cpu` selected first when one is named.
    fn ask_on(
        &mut self,
        cpu: Option<u32>,
        command: &str,
        deadline: Instant,
    ) -> Result<String, String> {
        let select = cpu.map(|cpu| format!("cpu {cpu}"));
        let commands: Vec<&str> = select.iter().map(String::as_str).chain([command]).collect();
        Ok(self.ask(&commands, deadline)?.concat())
    }

    /// Append the stack from `sp` up, read through `cpu`'s translation when
    /// one is named, to `out` under `title`.
    fn dump_stack(
        &mut self,
        out: &mut String,
        cpu: Option<u32>,
        sp: u64,
        title: &str,
        deadline: Instant,
    ) {
        let _ = writeln!(out, "--- {title} from {sp:#018x} ---");
        let dump = format!("x /{STACK_DUMP_WORDS}gx {sp:#x}");
        match self.ask_on(cpu, &dump, deadline) {
            Ok(stack) | Err(stack) => out.push_str(&stack),
        }
    }

    /// The cause the kernel's fatal latch kept, read off the stopped guest at
    /// `addr`, through `cpu`'s translation when one is named.
    fn kept_cause(&mut self, addr: u64, cpu: Option<u32>, deadline: Instant) -> String {
        let read = format!("x /{KEPT_BYTES}xb {addr:#x}");
        let verdict = match self.ask_on(cpu, &read, deadline) {
            Ok(answer) => {
                let bytes = memory_bytes(&answer);
                if bytes.len() < KEPT_BYTES {
                    String::from("unreadable")
                } else {
                    // The symbol was found through a view of little-endian
                    // images only.
                    decode_kept(&bytes, true)
                        .map_or_else(|| String::from("none"), |cause| cause.to_string())
                }
            }
            Err(reason) => String::from(reason.trim_end()),
        };
        format!("--- the cause the fatal latch kept: {verdict} ---\n")
    }
}

/// What a command printed: its reply less the echo of its own line.
fn printed(reply: &str) -> String {
    reply
        .split_once('\n')
        .map_or("", |(_, printed)| printed)
        .to_owned()
}

/// Counts the monitor's prompts in what it sends, one split across two reads
/// included.
#[derive(Debug, Default)]
struct PromptScan {
    /// Bytes of the prompt matched so far.
    matched: usize,
}

impl PromptScan {
    /// Prompts `bytes` completes.
    fn count(&mut self, bytes: &[u8]) -> usize {
        let prompt = MONITOR_PROMPT.as_bytes();
        let mut completed = 0;
        for &byte in bytes {
            // No proper prefix of the prompt is also a suffix of it, so a
            // mismatch can only restart the match at this byte.
            self.matched = if prompt.get(self.matched) == Some(&byte) {
                self.matched + 1
            } else {
                usize::from(prompt.first() == Some(&byte))
            };
            if self.matched == prompt.len() {
                completed += 1;
                self.matched = 0;
            }
        }
        completed
    }
}

/// Classify a child exit observed by [`supervise`]: an exit before the
/// serial-input script completed, before every requested pointer step was
/// sent, before a requested typed-text script finished, or before every
/// requested screendump was taken and verified, means the exchange the
/// vertical was meant to prove never happened — the run fails even when
/// the guest itself reported success. Otherwise the guest's own exit
/// status decides the outcome. `owed` is [`unfinished_scripts`]' answer.
fn exit_reason(owed: Option<String>, status: std::process::ExitStatus) -> DoneReason {
    match owed {
        Some(reason) => DoneReason::InjectionFailed(reason),
        None => DoneReason::Exited(status.code().unwrap_or(-1)),
    }
}

/// What a run still owed its scripts — the serial script's cursor, then every
/// unfinished injection script's — or `None` when nothing was left.
fn unfinished_scripts(
    spec: &Spec,
    serial_script: &SerialScriptState,
    injections: &InjectionState,
    captured: &Mutex<String>,
) -> Option<String> {
    let log = captured
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let notes: Vec<String> = [
        serial_script.incomplete_reason(&spec.serial_input),
        injections.incomplete_report(spec, &log),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// Helper exported for downstream consumers (e.g. `cargo xtask`) that need to
/// resolve a path relative to the workspace root irrespective of cwd. Kept in
/// this crate because it is used by both the binary entry-point in
/// `src/bin/run.rs` and the xtask driver.
#[must_use]
pub fn workspace_relative(root: &Path, rel: impl AsRef<OsStr>) -> PathBuf {
    let mut p = root.to_path_buf();
    p.push(Path::new(rel.as_ref()));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A [`Launch`] that starts a shell that exits at once wherever it is
    /// asked for anything, recording each spawn with its `on_terminal`, and
    /// each pid it was told of reaping with whether that was still a process;
    /// what it is told to note goes nowhere.
    #[derive(Default)]
    pub(crate) struct Recording {
        spawned: Mutex<Pids>,
        reaped: Mutex<Pids>,
    }

    /// Each pid a [`Recording`] saw, with the flag recorded beside it.
    pub(crate) type Pids = Vec<(u32, bool)>;

    impl Recording {
        /// The spawns and the reaps, in order.
        pub(crate) fn record(&self) -> (Pids, Pids) {
            let spawned = self.spawned.lock().expect("unpoisoned").clone();
            let reaped = self.reaped.lock().expect("unpoisoned").clone();
            (spawned, reaped)
        }
    }

    impl Launch for Recording {
        fn spawn(&self, _cmd: &mut Command, on_terminal: bool) -> io::Result<Child> {
            let child = Command::new("sh")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .spawn()?;
            self.spawned
                .lock()
                .expect("unpoisoned")
                .push((child.id(), on_terminal));
            Ok(child)
        }

        fn reaped(&self, pid: u32) {
            // A zombie is listed until it is waited for.
            let still = Command::new("ps")
                .args(["-p", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("ps runs")
                .success();
            self.reaped.lock().expect("unpoisoned").push((pid, still));
        }

        fn note(&self, _args: std::fmt::Arguments<'_>) {}
    }

    #[test]
    fn every_guest_spawned_is_reported_reaped_once() {
        let kernel = std::env::temp_dir().join(format!("launch-kernel-{}", std::process::id()));
        std::fs::write(&kernel, b"not a kernel").expect("a placeholder kernel");
        let spec = Spec::for_x86_64_kernel(&kernel).with_timeout(Duration::from_secs(60));
        let launch = Recording::default();
        let run = Runner::run(&spec, &launch);
        let interactive = Runner::run_interactive(&spec, &launch);
        let _ = std::fs::remove_file(&kernel);
        assert!(run.is_ok(), "{:?}", run.err());
        assert_eq!(interactive.ok(), Some(0), "the stand-in's own exit");
        let (spawned, reaped) = launch.record();
        let terminal: Vec<bool> = spawned.iter().map(|&(_, on)| on).collect();
        assert_eq!(
            terminal,
            [false, true],
            "a run's guest leads its own group; a session's stays on the terminal"
        );
        let gone: Vec<(u32, bool)> = spawned.iter().map(|&(pid, _)| (pid, false)).collect();
        assert_eq!(reaped, gone, "each reported reaped once, once it was");
    }

    #[test]
    fn a_screendump_names_the_display_device_it_attached() {
        let path = std::path::Path::new("/tmp/screen.ppm");
        assert_eq!(
            Display::VirtioGpu {
                width: 1024,
                height: 768,
                venus: false
            }
            .screendump(path),
            "screendump /tmp/screen.ppm display0"
        );
        assert_eq!(
            Display::Ramfb.screendump(path),
            "screendump /tmp/screen.ppm display0"
        );
        let options = "disable-legacy=on";
        let gpu = |venus| Display::VirtioGpu {
            width: 640,
            height: 480,
            venus,
        };
        for bus in [VirtioBus::Pci, VirtioBus::Mmio] {
            assert_eq!(
                Display::Ramfb.device(bus, options).as_deref(),
                Some("ramfb,id=display0")
            );
            assert_eq!(
                gpu(true).device(bus, options).as_deref(),
                Some(
                    "virtio-gpu-gl-pci,id=display0,xres=640,yres=480,hostmem=67108864,venus=on,\
                     blob=on,disable-legacy=on"
                ),
                "a Venus GPU is a PCI function of a board on {bus:?}"
            );
            assert_eq!(Display::None.device(bus, options), None);
        }
        assert_eq!(
            gpu(false).device(VirtioBus::Pci, options).as_deref(),
            Some("virtio-gpu-pci,id=display0,xres=640,yres=480,hostmem=67108864,disable-legacy=on")
        );
        assert_eq!(
            gpu(false).device(VirtioBus::Mmio, options).as_deref(),
            Some("virtio-gpu-device,id=display0,xres=640,yres=480")
        );
        assert!(gpu(true).venus() && !gpu(false).venus() && !Display::Ramfb.venus());
    }

    #[test]
    fn a_venus_gpu_is_refused_a_windowed_run() {
        let kernel = std::env::current_exe().expect("a file that exists");
        let venus = Display::VirtioGpu {
            width: 640,
            height: 480,
            venus: true,
        };
        let board = |arch| match arch {
            Arch::X86_64 => Spec::for_x86_64_kernel(kernel.clone()),
            Arch::Aarch64 => Spec::for_aarch64_kernel(kernel.clone()),
            Arch::Riscv64 => Spec::for_riscv64_kernel(kernel.clone()),
        };
        for arch in [Arch::X86_64, Arch::Aarch64, Arch::Riscv64] {
            let mut spec = board(arch);
            spec.devices.display = venus;
            validate_boot_inputs(&spec).expect("a test run attaches it");
            spec.session = SessionKind::WindowedInteractive;
            let refused = validate_boot_inputs(&spec).expect_err("refused");
            assert_eq!(refused.kind(), io::ErrorKind::Unsupported, "{arch:?}");
        }
    }

    #[test]
    fn the_software_vulkan_driver_is_found_by_the_library_its_manifest_names() {
        let root = std::env::temp_dir().join(format!("tairix-icd-{}", std::process::id()));
        let (first, second) = (root.join("first"), root.join("second"));
        std::fs::create_dir_all(&first).expect("a directory");
        std::fs::create_dir_all(&second).expect("a directory");
        let manifest = |library: &str| {
            format!("{{\n  \"ICD\": {{\n    \"library_path\": \"{library}\"\n  }}\n}}\n")
        };
        std::fs::write(first.join("intel_icd.json"), manifest("libvulkan_intel.so"))
            .expect("written");
        std::fs::write(second.join("a_icd.json"), manifest("libvulkan_radeon.so"))
            .expect("written");
        std::fs::write(
            second.join("lvp_icd.x86_64.json"),
            manifest("libvulkan_lvp.so"),
        )
        .expect("written");
        std::fs::write(second.join("notes.txt"), manifest("libvulkan_lvp.so")).expect("written");
        let dirs = [root.join("absent"), first.clone(), second.clone()];
        assert_eq!(
            software_vulkan_driver(&dirs).expect("found"),
            second.join("lvp_icd.x86_64.json")
        );
        let refused = software_vulkan_driver(&dirs[..2]).expect_err("none there");
        assert_eq!(refused.kind(), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&root).expect("cleaned up");
    }

    /// An ordinary pointer script must be exhausted, so a choreography that
    /// stopped part-way cannot pass on the guest's exit status; a *bounded*
    /// one may leave a tail unsent, but must still have started.
    #[test]
    fn a_bounded_pointer_script_may_leave_a_tail_unsent_but_must_start() {
        let script = |bounded: bool| {
            let spec = Spec::for_aarch64_kernel("/kernel")
                .with_pointer_step("ready", 1, PointerAction::Move { dx: 1, dy: 1 })
                .with_pointer_step("ready", 2, PointerAction::Move { dx: 2, dy: 2 });
            if bounded {
                spec.with_bounded_pointer_script()
            } else {
                spec
            }
        };
        let at = |step: usize| InjectionState {
            pointer_step: step,
            ..InjectionState::new(&Spec::for_aarch64_kernel("/kernel"), Servers::default())
        };

        let exhaustive = script(false);
        assert!(!at(0).pointer_done(&exhaustive), "no step sent");
        assert!(!at(1).pointer_done(&exhaustive), "a step still unsent");
        assert!(at(2).pointer_done(&exhaustive), "every step sent");

        let bounded = script(true);
        assert!(!at(0).pointer_done(&bounded), "a script that never fired");
        assert!(at(1).pointer_done(&bounded), "the tail is slack");
        assert!(at(2).pointer_done(&bounded));

        // Nothing requested is nothing to leave unsent, either way.
        let empty = Spec::for_aarch64_kernel("/kernel").with_bounded_pointer_script();
        assert!(at(0).pointer_done(&empty));
    }

    #[test]
    fn a_change_of_disc_names_the_drive_the_disc_was_attached_as() {
        let spec = Spec::for_aarch64_kernel("/kernel")
            .with_optical_disc("/tmp/first.iso")
            .with_optical_disc_change("checked", Path::new("/tmp/next.iso"));
        let attached = optical_disc_args(&spec)
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with("if=none,id=optical0,"));
        assert!(attached);
        assert_eq!(
            spec.monitor_commands,
            [MonitorCommand {
                ready_marker: String::from("checked"),
                ready_occurrences: 1,
                command: String::from("change optical0 \"/tmp/next.iso\" raw read-only"),
            }]
        );
    }

    /// A run cut short mid-choreography names every cursor that stopped and
    /// how far each one's gate had got, so the report alone says which
    /// witness never came; a finished run owes nothing.
    #[test]
    fn an_unfinished_injection_report_names_each_stalled_step_and_its_gate() {
        let spec = Spec::for_aarch64_kernel("/kernel")
            .with_pointer_step("shown", 1, PointerAction::Click(MouseButton::Primary))
            .with_pointer_step("shown", 2, PointerAction::Click(MouseButton::Primary))
            .with_typed_keys("focused", 1, "sleep 3600\n")
            .with_typed_keys("armed", 1, "\u{3}true\n")
            .with_screendump("revealed", 1, "/tmp/dump.ppm")
            .with_monitor_command("down", 1, "set_link net0 off");
        let stalled = InjectionState {
            pointer_step: 1,
            typed_step: 1,
            typed_in_step: 2,
            dump_state: DumpState::Sent,
            ..InjectionState::new(&spec, Servers::default())
        };
        let report = stalled
            .incomplete_report(&spec, "shown focused revealed")
            .expect("every script was left unfinished");
        for part in [
            "pointer step 2 of 2 unsent, its marker \"shown\" seen 1 of 2 times",
            "typed step 2 of 2 has 2 of 6 keys sent, its marker \"armed\" seen 0 of 1 times",
            "screendump 1 of 1 taken but its image is not yet complete, its marker \
             \"revealed\" seen 1 of 1 times",
            "monitor command 1 of 1 unsent, its marker \"down\" seen 0 of 1 times",
        ] {
            assert!(report.contains(part), "{part:?} missing from {report:?}");
        }

        let finished = InjectionState {
            pointer_step: 2,
            typed_step: 2,
            dump_step: 1,
            monitor_step: 1,
            ..InjectionState::new(&spec, Servers::default())
        };
        assert_eq!(finished.incomplete_report(&spec, ""), None);
    }

    /// The pass status is the only one that passes. `0` is what QEMU exits with
    /// when the machine is reset or powered off or QEMU is told to quit, so a
    /// guest killed mid-run read as one that had passed.
    #[test]
    fn only_the_pass_status_is_a_pass() {
        let pass = i32::from(tairix_arch_api::qemu_exit::PASS_STATUS);
        for status in -1..=i32::from(u8::MAX) {
            match Outcome::from_qemu_status(status, "log".into()) {
                Outcome::Pass { serial } => {
                    assert_eq!(status, pass);
                    assert_eq!(serial, "log");
                }
                Outcome::Fail {
                    status: read,
                    serial,
                } => {
                    assert_ne!(status, pass);
                    assert_eq!((read, serial.as_str()), (status, "log"));
                }
                other => panic!("no exit status is {other:?}"),
            }
        }
    }

    #[test]
    fn append_stderr_surfaces_qemu_diagnostics_under_a_banner() {
        // Regression: a guest that fails before reaching its serial
        // console (e.g. QEMU aborting on a corrupted pflash store) left
        // the reported log empty, because the diagnostic landed on QEMU's
        // stderr, which the supervisor discarded. The failure log must
        // now carry that stderr.
        let mut serial = String::from("partial guest serial");
        let err = Mutex::new(String::from(
            "qemu-system-x86_64: system firmware block device pflash1 has invalid size 0\n",
        ));
        append_stderr(&mut serial, &err);
        assert!(serial.contains("--- qemu stderr ---"));
        assert!(serial.contains("invalid size 0"));
        assert!(serial.starts_with("partial guest serial\n"));
    }

    #[test]
    fn append_stderr_is_a_noop_when_stderr_is_empty() {
        let mut serial = String::from("clean serial log\n");
        append_stderr(&mut serial, &Mutex::new(String::new()));
        assert_eq!(serial, "clean serial log\n");
        // Whitespace-only stderr is treated as empty too.
        let mut serial = String::from("clean serial log\n");
        append_stderr(&mut serial, &Mutex::new(String::from("   \n")));
        assert_eq!(serial, "clean serial log\n");
    }

    #[test]
    fn a_hang_report_names_only_addresses_inside_a_function() {
        // The `size` guard is what stops the legend inventing a call site:
        // an address past the last function's extent (a stack value, a small
        // constant) resolves to nothing rather than to whatever symbol
        // happens to precede it.
        let functions = [(0x1000_u64, 0x10_u64, "first"), (0x2000, 0x20, "second")];
        assert_eq!(
            resolve_addr(&functions, 0x1000).as_deref(),
            Some("first+0x0")
        );
        assert_eq!(
            resolve_addr(&functions, 0x100c).as_deref(),
            Some("first+0xc")
        );
        // In the gap between the two functions, and past the last one.
        assert_eq!(resolve_addr(&functions, 0x1010), None);
        assert_eq!(resolve_addr(&functions, 0x2100), None);
        // Below the first function.
        assert_eq!(resolve_addr(&functions, 0x0fff), None);
        assert_eq!(
            resolve_addr(&functions, 0x2004).as_deref(),
            Some("second+0x4")
        );
    }

    #[test]
    fn the_hang_report_scan_takes_register_values_and_nothing_else() {
        // A QEMU register dump writes addresses bare and everything else
        // around them: the scan must pick up the 32- and 64-bit register
        // values and skip the register indices, small decimal fields, and
        // the PSTATE mnemonics that are themselves hex letters.
        let dump = "CPU#0\n PC=0000000040444cd4 X00=0000000000000002\n                    PSTATE=600003c5 -ZC- EL1h\n* CPU #0: thread_id=2669729\n";
        assert_eq!(
            hex_words(dump),
            vec![0x0000_0000_4044_4cd4, 0x0000_0000_0000_0002, 0x6000_03c5]
        );
    }

    /// Best effort: the verdict belongs to the run, so an image that is not
    /// ELF costs the legend and the kept cause, never the report.
    #[test]
    fn an_image_that_is_not_elf_yields_no_legend() {
        assert_eq!(
            KernelSymbols::read(b"not an elf image"),
            KernelSymbols::default()
        );
        assert!(symbol_legend(&[], &["PC=0000000040444cd4"]).is_empty());
    }

    /// A report names code by sized functions only, sorted for the search,
    /// and finds the kept cause by its own name and type, never a function's.
    #[test]
    fn a_report_keeps_the_symbols_it_can_use() {
        let symbols = KernelSymbols::from_defined([
            (STT_FUNC, 0x2000, 0x20, "second"),
            (STT_FUNC, 0x1000, 0x10, "first"),
            (STT_FUNC, 0x3000, 0, "unsized"),
            (STT_FUNC, 0, 0x10, "undefined"),
            (STT_FUNC, 0x5000, 0x10, KEPT_SYMBOL),
            (STT_OBJECT, 0x4000, 0x20, "another_object"),
            (STT_OBJECT, 0x6000, 0x68, KEPT_SYMBOL),
            (STT_OBJECT, 0x7000, 0x68, KEPT_SYMBOL),
        ]);
        assert_eq!(
            symbols.functions,
            [
                (0x1000, 0x10, "first"),
                (0x2000, 0x20, "second"),
                (0x5000, 0x10, KEPT_SYMBOL)
            ]
        );
        assert_eq!(symbols.kept, Some(0x6000));
        assert_eq!(
            symbol_legend(&symbols.functions, &["pc 0000000000002004"]),
            "--- kernel text addresses named above ---\n0x0000000000002004  second+0x4\n"
        );
    }

    #[test]
    fn every_outcome_surfaces_its_transcript() {
        // The runner persists the transcript once per run, off this accessor,
        // so a variant that hid its own log would silently leave that run's
        // evidence on the floor — a pass most of all.
        for outcome in [
            Outcome::Pass {
                serial: "pass log".into(),
            },
            Outcome::Fail {
                status: 1,
                serial: "pass log".into(),
            },
            Outcome::Timeout {
                budget: Duration::from_secs(1),
                serial: "pass log".into(),
                cpu_state: CpuState::default(),
            },
            Outcome::RuntimeCeilingExceeded {
                ceiling: Duration::from_secs(2),
                silent_for: Duration::ZERO,
                serial: "pass log".into(),
                cpu_state: CpuState::default(),
            },
            Outcome::Fatal {
                record: "[ERROR] id=4012 kernel stack corrupt cpu=0".into(),
                serial: "pass log".into(),
                cpu_state: CpuState::default(),
            },
        ] {
            assert_eq!(outcome.serial(), "pass log");
        }
    }

    #[test]
    fn reset_success_marker_accepts_a_marked_reset_exit() {
        // A guest that resets (status 0 under -no-reboot) having printed the
        // required marker is the takeover vertical's success: Pass.
        let spec = Spec::for_x86_64_kernel("/tmp/k").with_reset_success_marker("memtest: PASSED");
        let serial = String::from("... memtest: PASSED \u{2014} 181 MiB tested. Resetting.");
        assert!(matches!(
            outcome_from_done(DoneReason::Exited(0), &spec, serial),
            Outcome::Pass { .. }
        ));
    }

    #[test]
    fn reset_success_marker_rejects_an_unmarked_reset_exit() {
        // A crash that merely triple-faults into a reset (status 0) without
        // ever printing the marker must still fail loud, not pass by accident.
        let spec = Spec::for_x86_64_kernel("/tmp/k").with_reset_success_marker("memtest: PASSED");
        match outcome_from_done(DoneReason::Exited(0), &spec, "partial boot".into()) {
            Outcome::Fail { status, serial } => {
                assert_eq!(status, 0);
                assert_eq!(serial, "partial boot");
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn reset_success_marker_rejects_a_nonzero_exit_even_with_the_marker() {
        // Only a clean reset (status 0) is the success signal; a non-zero exit
        // is a failure regardless of what the guest printed.
        let spec = Spec::for_x86_64_kernel("/tmp/k").with_reset_success_marker("memtest: PASSED");
        match outcome_from_done(DoneReason::Exited(1), &spec, "memtest: PASSED".into()) {
            Outcome::Fail { status, .. } => assert_eq!(status, 1),
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn without_a_reset_marker_only_the_pass_status_passes() {
        for spec in [
            Spec::for_x86_64_kernel("/tmp/k"),
            Spec::for_aarch64_kernel("/tmp/k"),
            Spec::for_riscv64_kernel("/tmp/k"),
        ] {
            assert!(matches!(
                outcome_from_done(DoneReason::Exited(0), &spec, String::new()),
                Outcome::Fail { status: 0, .. }
            ));
            let pass = i32::from(tairix_arch_api::qemu_exit::PASS_STATUS);
            assert!(matches!(
                outcome_from_done(DoneReason::Exited(pass), &spec, String::new()),
                Outcome::Pass { .. }
            ));
        }
    }

    #[test]
    fn completion_gate_builder_records_the_shared_gate() {
        // By default there is no gate: the run is driven solely by the guest.
        let plain = Spec::for_riscv64_kernel("/tmp/k");
        assert!(plain.completion_gate.is_none());
        // `with_completion_gate` records the shared gate the harness observer
        // writes; the same `Arc` is what the runner reads each poll tick.
        let gate = Arc::new(ObserverGate::default());
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_completion_gate(Arc::clone(&gate));
        let recorded = spec.completion_gate.clone().expect("gate recorded");
        assert_eq!(recorded.observation(), Observation::Watching);
        gate.confirm();
        assert_eq!(
            recorded.observation(),
            Observation::Confirmed,
            "the recorded gate is the same one the harness writes"
        );
    }

    #[test]
    fn completed_by_gate_scores_pass_regardless_of_arch_convention() {
        // The out-of-guest observer's confirmation is success on its own: the
        // guest never wrote a debug-exit code (it did not self-exit), so the
        // outcome must be Pass without consulting the per-arch status rule.
        let gate = Arc::new(ObserverGate::default());
        gate.confirm();
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_completion_gate(gate);
        assert!(matches!(
            outcome_from_done(DoneReason::Completed, &spec, "campaign log".into()),
            Outcome::Pass { .. }
        ));
    }

    #[test]
    fn a_gate_still_watching_lets_the_run_continue() {
        let spec = Spec::for_riscv64_kernel("/tmp/k")
            .with_completion_gate(Arc::new(ObserverGate::default()));
        assert!(
            completion(&spec, false, || None).is_none(),
            "an observer with no verdict yet must not end the run"
        );
        // An ungated run never consults an observer at all.
        assert!(completion(&Spec::for_riscv64_kernel("/tmp/k"), false, || None).is_none());
    }

    #[test]
    fn a_confirmed_gate_passes_only_a_run_whose_script_is_done() {
        let gate = Arc::new(ObserverGate::default());
        gate.confirm();
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_completion_gate(gate);
        assert!(
            completion(&spec, false, || Some(String::from("serial step 7 unsent"))).is_none(),
            "a confirmation with the script under way must let the run go on"
        );
        assert!(matches!(
            completion(&spec, false, || None),
            Some(DoneReason::Completed)
        ));
    }

    /// A guest that reports no status passes once it has printed its witness,
    /// and not while a script is under way; one that shuts down without it
    /// has not come up.
    #[test]
    fn a_printed_witness_passes_a_run_whose_script_is_done() {
        let spec = Spec::for_aarch64_kernel("/tmp/k").with_success_witness("up");
        assert!(completion(&spec, false, || None).is_none());
        assert!(completion(&spec, true, || Some(String::from("step 7 unsent"))).is_none());
        let Some(done) = completion(&spec, true, || None) else {
            panic!("a printed witness ends the run");
        };
        assert!(outcome_from_done(done, &spec, "up".into()).is_pass());
        assert!(!outcome_from_done(DoneReason::Exited(0), &spec, "down".into()).is_pass());
    }

    /// The drain raises the witness once the guest prints it, wherever its
    /// output is cut.
    #[test]
    fn the_serial_drain_raises_the_witness_the_spec_names() {
        let spec = Spec::for_aarch64_kernel("/tmp/k").with_success_witness("came up");
        let flags = ReadinessFlags::new(&spec);
        let watched = flags.watch_list(&spec);
        let drain = |text: &'static str| {
            let captured = Mutex::new(String::new());
            drain_stream(Some(text.as_bytes()), &captured, &watched, None).expect("drained");
            flags.witness.load(Ordering::Acquire)
        };
        assert!(!drain("coming up\n"));
        assert!(drain("it came up\n"));
        let unwatched = Spec::for_aarch64_kernel("/tmp/k");
        assert!(ReadinessFlags::new(&unwatched)
            .watch_list(&unwatched)
            .is_empty());
    }

    #[test]
    fn an_abandoned_gate_ends_the_run_with_the_observers_reason() {
        // The regression this pins: an observer that stops watching can never
        // confirm, so a runner that only looked for a confirmation would wait
        // out the whole absolute ceiling and then blame the guest for not
        // finishing. The reason must reach the report from the side the fault
        // is on.
        let gate = Arc::new(ObserverGate::default());
        gate.abandon("netstack peer: inbound v6 echo campaign incomplete");
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_completion_gate(Arc::clone(&gate));
        let Some(DoneReason::ObserverAbandoned(reason)) = completion(&spec, false, || None) else {
            panic!("an abandoned gate must end the run at once");
        };
        assert_eq!(reason, "netstack peer: inbound v6 echo campaign incomplete");
        // And it fails the run, carrying the reason where a reader will find
        // it — the same channel a drain or injection failure uses.
        let outcome = outcome_from_done(
            DoneReason::ObserverAbandoned(reason),
            &spec,
            "guest log".into(),
        );
        let Outcome::Fail { serial, .. } = outcome else {
            panic!("an abandoned observer must fail the run");
        };
        assert!(serial.contains("guest log"), "the transcript is kept");
        assert!(
            serial.contains("inbound v6 echo campaign incomplete"),
            "the observer's reason rides the report: {serial}"
        );
    }

    #[test]
    fn a_confirmation_is_never_overwritten_by_a_later_abandonment() {
        // An observer that meets its verdict and *then* fails to shut down
        // cleanly has still proved the round trip; the confirmation wins.
        let gate = ObserverGate::default();
        gate.confirm();
        gate.abandon("shutdown went wrong");
        assert_eq!(gate.observation(), Observation::Confirmed);
        // The first abandonment reason is the diagnosis, so a later one does
        // not displace it either.
        let other = ObserverGate::default();
        other.abandon("first");
        other.abandon("second");
        assert_eq!(other.observation(), Observation::Abandoned("first".into()));
    }

    #[test]
    fn an_unfinished_run_reports_the_ceiling_and_the_silence_that_diagnoses_it() {
        // A run that reaches its ceiling is *not* the same failure as a guest
        // that fell silent, and the report must not collapse them: the silence
        // at the kill is what tells a reader which hunt to start. A guest that
        // was still talking (silence far below the ceiling) never finished
        // while alive; one that went quiet early stalled, with the
        // transcript's last line as the stall point.
        let budget = Duration::from_secs(360);
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_timeout(budget);
        let live_but_unfinished = outcome_from_done(
            DoneReason::CeilingExceeded {
                silent_for: Duration::from_millis(20),
                cpu_state: CpuState::default(),
                script_pending: None,
            },
            &spec,
            "campaign log".into(),
        );
        match live_but_unfinished {
            Outcome::RuntimeCeilingExceeded {
                ceiling,
                silent_for,
                serial,
                ..
            } => {
                assert_eq!(ceiling, spec.runtime_ceiling());
                assert_eq!(silent_for, Duration::from_millis(20));
                assert_eq!(serial, "campaign log");
            }
            other => panic!("an unfinished run must not be reported as {other:?}"),
        }

        // The stalled shape carries its own silence, so the two are
        // distinguishable from the report alone.
        let stalled = outcome_from_done(
            DoneReason::CeilingExceeded {
                silent_for: Duration::from_secs(355),
                cpu_state: CpuState::default(),
                script_pending: None,
            },
            &spec,
            "boot log".into(),
        );
        let Outcome::RuntimeCeilingExceeded { silent_for, .. } = stalled else {
            panic!("a run stopped at its ceiling must report the ceiling outcome");
        };
        assert_eq!(silent_for, Duration::from_secs(355));
    }

    #[test]
    fn a_silent_guest_is_still_reported_as_a_plain_timeout() {
        // The inactivity budget keeps its own outcome, so a guest that stops
        // talking reads as a timeout rather than as an unfinished run.
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_timeout(Duration::from_secs(60));
        assert!(matches!(
            outcome_from_done(
                DoneReason::TimedOut {
                    cpu_state: CpuState::default(),
                    script_pending: None,
                },
                &spec,
                "boot log".into()
            ),
            Outcome::Timeout { budget, .. } if budget == Duration::from_secs(60)
        ));
    }

    #[test]
    fn a_run_killed_mid_script_names_the_step_it_was_waiting_on() {
        // Regression: a run killed at its ceiling or inactivity budget said
        // only that the guest never finished, even when the runner itself had
        // not yet typed the next line. That misassigns the failure — the guest
        // was never asked — and it cost a whole diagnosis cycle on the x86_64
        // audio vertical. Every short ending now states the script's position.
        let steps = [
            SerialInjection {
                ready_marker: "Password".into(),
                witness: false,
                delay_after_marker: Duration::ZERO,
                line: "root\n".into(),
            },
            SerialInjection {
                ready_marker: "root@tairix ~% ".into(),
                witness: false,
                delay_after_marker: Duration::ZERO,
                line: "audiotone\n".into(),
            },
        ];

        // Waiting on a marker: the runner has typed nothing, so the guest
        // cannot be blamed for not answering.
        let waiting = SerialScriptState {
            step: 1,
            search_from: 8,
            matched: None,
        };
        let note = waiting
            .incomplete_reason(&steps)
            .expect("an unfinished script must explain itself");
        assert!(note.contains("1 of 2 steps sent"), "{note}");
        assert!(note.contains("\"root@tairix ~% \""), "{note}");
        assert!(note.contains("never seen"), "{note}");

        // Marker matched with the line part-typed: the guest *was* typed at
        // and stopped consuming, which is the opposite diagnosis.
        let typed_at = SerialScriptState {
            step: 1,
            search_from: 8,
            matched: Some(PendingSerialStep {
                matched_end: 23,
                send_at: Instant::now(),
                byte: 3,
            }),
        };
        let note = typed_at
            .incomplete_reason(&steps)
            .expect("a part-typed step must explain itself");
        assert!(note.contains("3 of 10 bytes"), "{note}");
        assert!(note.contains("matched"), "{note}");

        // A completed script has nothing to report, so a clean run's
        // transcript stays clean.
        let done = SerialScriptState {
            step: 2,
            search_from: 23,
            matched: None,
        };
        assert_eq!(done.incomplete_reason(&steps), None);

        // The note reaches the report: it rides the transcript, which is
        // what every runner persists and prints.
        let spec = Spec::for_x86_64_kernel("/tmp/k");
        let killed = outcome_from_done(
            DoneReason::CeilingExceeded {
                silent_for: Duration::ZERO,
                cpu_state: CpuState::default(),
                script_pending: waiting.incomplete_reason(&steps),
            },
            &spec,
            "boot log".into(),
        );
        assert!(
            killed
                .serial()
                .contains("tairix-qemu: serial input script incomplete"),
            "the ceiling report must carry the script note: {:?}",
            killed.serial(),
        );
    }

    #[test]
    fn a_guest_that_keeps_talking_without_finishing_is_killed_at_the_ceiling() {
        // The regression this ceiling exists for: a guest that never completes
        // but keeps printing resets the inactivity heartbeat forever, so the
        // heartbeat alone can never end its run — one such guest wedged the
        // whole test matrix indefinitely. Stood up with an ordinary chattering
        // child rather than a real guest, because the fault is in the
        // supervision loop, not in any architecture's boot path.
        //
        // The child prints a hundred times more often than the silence budget
        // allows, so the heartbeat cannot fire however loaded the host is: the
        // ceiling is provably the bound under test, and the assertion is not a
        // timing race.
        let mut command = Command::new("sh");
        command
            .args(["-c", "while :; do echo tick; sleep 0.02; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().expect("spawn the chattering child");

        let spec = Spec::for_riscv64_kernel("/tmp/k").with_timeout(Duration::from_secs(2));
        let started = Instant::now();
        let outcome =
            supervise(child, &spec, None, Servers::default()).expect("supervision must not error");
        let elapsed = started.elapsed();

        match outcome {
            Outcome::RuntimeCeilingExceeded {
                ceiling,
                silent_for,
                ..
            } => {
                assert_eq!(ceiling, spec.runtime_ceiling());
                assert!(
                    silent_for < spec.timeout,
                    "the child was still talking at the kill, so its reported silence \
                     must be below the inactivity budget, got {silent_for:?}"
                );
            }
            other => panic!("a live, never-finishing child must hit the ceiling, got {other:?}"),
        }
        assert!(
            elapsed >= spec.runtime_ceiling(),
            "the run must last its whole ceiling, took {elapsed:?}"
        );
        assert!(
            elapsed < spec.runtime_ceiling() * 4,
            "the run must end promptly at its ceiling, took {elapsed:?}"
        );
    }

    #[test]
    fn a_pass_carries_the_transcript_a_later_assertion_needs() {
        // A guest exiting successfully does not finish the verification: the
        // caller still asserts its screendumps and its link peer's verdict.
        // Dropping the transcript on the pass path left those failures with
        // nothing to diagnose from, which is why the pass carries it too.
        let spec = Spec::for_riscv64_kernel("/tmp/k");
        let Outcome::Pass { serial } =
            outcome_from_done(DoneReason::Completed, &spec, "boot log".into())
        else {
            panic!("a gated completion is a pass");
        };
        assert_eq!(serial, "boot log");
    }

    #[test]
    fn the_runtime_ceiling_outlasts_the_inactivity_budget_it_is_derived_from() {
        // One declared budget yields both bounds, so they cannot drift apart,
        // and the ceiling is the looser of the two: a guest that merely falls
        // silent must be diagnosed as a timeout, never mislabelled as an
        // unfinished run.
        let spec = Spec::for_riscv64_kernel("/tmp/k").with_timeout(Duration::from_secs(60));
        assert!(spec.runtime_ceiling() > spec.timeout);
        assert_eq!(spec.runtime_ceiling(), Duration::from_secs(120));
    }

    #[test]
    fn a_declared_runtime_ceiling_replaces_the_derived_one_and_keeps_the_budget_sharp() {
        // A guest whose success is one long sweep needs a ceiling sized to that
        // work, not to a multiple of how long it may go quiet — while the
        // silence budget stays exactly as tight as it was.
        let spec = Spec::for_aarch64_kernel("/tmp/k")
            .with_timeout(Duration::from_secs(60))
            .with_runtime_ceiling(Duration::from_mins(15));
        assert_eq!(spec.runtime_ceiling(), Duration::from_mins(15));
        assert_eq!(spec.timeout, Duration::from_secs(60));
    }

    #[test]
    fn a_declared_ceiling_below_the_inactivity_budget_is_floored_at_it() {
        // A ceiling inside the silence budget would end every run before a
        // silent guest could ever be diagnosed as hung, collapsing the two
        // distinct faults into one; the budget is therefore the floor.
        let spec = Spec::for_x86_64_kernel("/tmp/k")
            .with_timeout(Duration::from_secs(60))
            .with_runtime_ceiling(Duration::from_secs(5));
        assert_eq!(spec.runtime_ceiling(), Duration::from_secs(60));
    }

    #[test]
    fn spec_for_x86_64_defaults_are_architecture_neutral() {
        // The generic Spec carries only architecture-neutral fields; the
        // x86_64-specific defaults (RAM size, OVMF flags) are owned by
        // the per-arch module and asserted by its own unit tests.
        let s = Spec::for_x86_64_kernel("/tmp/k");
        assert_eq!(s.arch, Arch::X86_64);
        assert_eq!(s.cpus, 1);
        assert_eq!(s.timeout, Duration::from_secs(60));
        assert!(s.extra_args.is_empty());
    }

    #[test]
    fn spec_with_cpus_clamps_to_at_least_one() {
        let s = Spec::for_x86_64_kernel("/tmp/k").with_cpus(0);
        assert_eq!(s.cpus, 1);
    }

    #[test]
    fn spec_with_timeout_overrides_the_default() {
        let s = Spec::for_x86_64_kernel("/tmp/k").with_timeout(Duration::from_secs(7));
        assert_eq!(s.timeout, Duration::from_secs(7));
    }

    #[test]
    fn progress_clock_resets_the_heartbeat_only_when_output_grows() {
        let start = Instant::now();
        let mut clock = ProgressClock::new(start);
        // Growth is progress: the heartbeat moves to the observation instant.
        assert!(clock.observe(10, start + Duration::from_secs(1)));
        assert_eq!(
            clock.idle_for(start + Duration::from_secs(1)),
            Duration::ZERO
        );
        // No growth (equal or shorter) is not progress and never moves it.
        assert!(!clock.observe(10, start + Duration::from_secs(2)));
        assert!(!clock.observe(3, start + Duration::from_secs(3)));
        // Idle is measured from the last growth, not the last observation.
        assert_eq!(
            clock.idle_for(start + Duration::from_secs(4)),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn progress_clock_idle_only_reaches_the_budget_after_real_silence() {
        let start = Instant::now();
        let budget = Duration::from_secs(60);
        let mut clock = ProgressClock::new(start);
        // A guest that keeps emitting output, however slowly, never lets the
        // idle time reach the budget — this is what makes a slow guest safe
        // to co-schedule without a flaky timeout.
        let mut now = start;
        for _ in 0..100 {
            now += Duration::from_secs(30);
            assert!(clock.observe(clock.seen_len + 1, now));
            assert!(clock.idle_for(now) < budget);
        }
        // Once the output truly stops, the idle time crosses the budget.
        assert!(clock.idle_for(now + budget) >= budget);
    }

    #[test]
    fn missing_kernel_returns_not_found() {
        let s = Spec::for_x86_64_kernel("/definitely/not/a/real/path");
        let err = Runner::run(&s, &Direct).expect_err("missing kernel should fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn with_virtio_blk_records_the_backing_image() {
        let s = Spec::for_x86_64_kernel("/tmp/k").with_virtio_blk("/tmp/disk.img");
        assert_eq!(s.block_devices.len(), 1);
        assert_eq!(s.block_devices[0].image, PathBuf::from("/tmp/disk.img"));
    }

    #[test]
    fn with_virtio_keyboard_records_the_injection_request() {
        let s = Spec::for_aarch64_kernel("/tmp/k").with_virtio_keyboard("ready-marker", "a");
        let k = s.input_keyboard.expect("keyboard injection recorded");
        assert_eq!(k.ready_marker, "ready-marker");
        assert_eq!(k.key, "a");
    }

    #[test]
    fn without_virtio_keyboard_records_no_injection() {
        let s = Spec::for_aarch64_kernel("/tmp/k");
        assert_eq!(s.input_keyboard, None);
    }

    #[test]
    fn with_serial_input_records_the_script_steps_in_order() {
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_serial_input("Username: ", Duration::ZERO, "root\n")
            .with_serial_input("Password: ", Duration::from_secs(1), "wrong\n");
        assert_eq!(s.serial_input.len(), 2);
        assert_eq!(s.serial_input[0].ready_marker, "Username: ");
        assert_eq!(s.serial_input[0].delay_after_marker, Duration::ZERO);
        assert_eq!(s.serial_input[0].line, "root\n");
        assert_eq!(s.serial_input[1].ready_marker, "Password: ");
        assert_eq!(s.serial_input[1].delay_after_marker, Duration::from_secs(1));
        assert_eq!(s.serial_input[1].line, "wrong\n");
    }

    #[test]
    fn serial_script_waits_for_each_steps_declared_delay() {
        let start = Instant::now();
        let steps = [SerialInjection {
            ready_marker: String::from("root@tairix ~% "),
            witness: false,
            delay_after_marker: Duration::from_secs(1),
            line: String::from("s"),
        }];
        let captured = Mutex::new(String::from("root@tairix ~% "));
        let mut output = Some(Vec::new());
        let mut state = SerialScriptState::default();

        advance_serial_script(&steps, &captured, &mut output, &mut state, start)
            .expect("observe marker");
        assert_eq!(state.step, 0, "step must remain pending during delay");
        assert!(output.as_ref().expect("writer").is_empty());

        advance_serial_script(
            &steps,
            &captured,
            &mut output,
            &mut state,
            start + Duration::from_millis(999),
        )
        .expect("remain delayed");
        assert_eq!(state.step, 0);
        assert!(output.as_ref().expect("writer").is_empty());

        advance_serial_script(
            &steps,
            &captured,
            &mut output,
            &mut state,
            start + Duration::from_secs(1),
        )
        .expect("send after delay");
        assert_eq!(state.step, 1);
        assert_eq!(output.expect("writer"), b"s");
    }

    #[test]
    fn serial_script_types_at_most_one_byte_per_supervision_tick() {
        let start = Instant::now();
        let steps = [SerialInjection {
            ready_marker: String::from("prompt"),
            witness: false,
            delay_after_marker: Duration::ZERO,
            line: String::from("ab"),
        }];
        let captured = Mutex::new(String::from("prompt"));
        let mut output = Some(Vec::new());
        let mut state = SerialScriptState::default();

        advance_serial_script(&steps, &captured, &mut output, &mut state, start)
            .expect("type first byte");
        assert_eq!(state.step, 0, "the second byte remains pending");
        assert_eq!(output.as_ref().expect("writer"), b"a");

        advance_serial_script(&steps, &captured, &mut output, &mut state, start)
            .expect("type second byte on the next tick");
        assert_eq!(state.step, 1);
        assert_eq!(output.expect("writer"), b"ab");
    }

    /// A one-shot record that landed before the previous step's match still
    /// opens its witness step, and does not pull the cursor back for the
    /// prompts after it.
    #[test]
    fn a_witness_that_landed_before_the_cursor_still_opens_its_step() {
        let start = Instant::now();
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_serial_input("Username: ", Duration::ZERO, "u")
            .with_serial_witness("id=7 the sound played out", Duration::ZERO, "w")
            .with_serial_input("Password: ", Duration::ZERO, "p");
        let captured = Mutex::new(String::from(
            "Password: id=7 the sound played out\nUsername: ",
        ));
        let mut output = Some(Vec::new());
        let mut state = SerialScriptState::default();
        for _ in 0..4 {
            advance_serial_script(&s.serial_input, &captured, &mut output, &mut state, start)
                .expect("advance");
        }
        assert_eq!(
            output.as_ref().expect("writer"),
            b"uw",
            "the witness behind it"
        );
        assert_eq!(state.step, 2, "the earlier prompt is not taken again");
        captured
            .lock()
            .expect("the transcript")
            .push_str("\nPassword: ");
        advance_serial_script(&s.serial_input, &captured, &mut output, &mut state, start)
            .expect("advance");
        assert_eq!(output.expect("writer"), b"uwp");
        assert_eq!(state.step, 3);
    }

    #[test]
    fn without_serial_input_records_no_injection() {
        let s = Spec::for_aarch64_kernel("/tmp/k");
        assert!(s.serial_input.is_empty());
    }

    struct InterruptedOnceReader {
        step: u8,
    }

    impl Read for InterruptedOnceReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let bytes = match self.step {
                0 => b"boot\n".as_slice(),
                1 => {
                    self.step += 1;
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                2 => b"ready marker\n".as_slice(),
                _ => return Ok(0),
            };
            self.step += 1;
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn drain_stream_retries_an_interrupted_read() {
        let captured = Mutex::new(String::new());
        let seen = Arc::new(AtomicBool::new(false));
        let markers = [(String::from("ready marker"), 1, Arc::clone(&seen))];
        let reader = InterruptedOnceReader { step: 0 };

        drain_stream(Some(reader), &captured, &markers, None).expect("drain after interruption");

        assert!(seen.load(Ordering::Acquire));
        assert_eq!(
            captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
            "boot\nready marker\n"
        );
    }

    struct FailedReader;

    impl Read for FailedReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "fixture failure"))
        }
    }

    #[test]
    fn drain_stream_propagates_a_hard_read_error() {
        let captured = Mutex::new(String::new());
        let err =
            drain_stream(Some(FailedReader), &captured, &[], None).expect_err("hard read error");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert!(err.to_string().contains("fixture failure"));
    }

    #[test]
    fn drain_join_distinguishes_clean_eof_from_failure() {
        assert_eq!(drain_join_result(Ok(Ok(())), "serial output"), Ok(()));

        let read_error = io::Error::new(io::ErrorKind::BrokenPipe, "fixture failure");
        let err = drain_join_result(Ok(Err(read_error)), "serial output")
            .expect_err("hard drain failure");
        assert!(err.contains("serial output drain failed"));

        let panic: std::thread::Result<io::Result<()>> = Err(Box::new("fixture panic"));
        let err = drain_join_result(panic, "qemu stderr").expect_err("drain panic");
        assert_eq!(err, "qemu stderr drain thread panicked");
    }

    #[test]
    fn drain_stream_raises_each_marker_flag_independently() {
        // Two markers watched on one stream: each flag flips exactly when
        // its own substring has arrived, so the key and serial injections
        // never trip on each other's readiness.
        let captured = Mutex::new(String::new());
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        let markers = [
            (String::from("queue armed"), 1, Arc::clone(&first)),
            (String::from("tairix$ "), 1, Arc::clone(&second)),
        ];
        let feed: &[u8] = b"boot ok\nqueue armed\nbanner\ntairix$ ";
        drain_stream(Some(feed), &captured, &markers, None).expect("drain markers");
        assert!(first.load(Ordering::Acquire));
        assert!(second.load(Ordering::Acquire));
        assert_eq!(
            captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
            "boot ok\nqueue armed\nbanner\ntairix$ "
        );
    }

    #[test]
    fn drain_stream_waits_for_the_required_marker_occurrence_count() {
        // Two driver instances each print the same armed marker; a
        // marker requiring two occurrences must not fire on the first
        // (the mouse instance arming before the keyboard's), only once
        // both have appeared.
        let captured = Mutex::new(String::new());
        let seen = Arc::new(AtomicBool::new(false));
        let markers = [(String::from("sc=irq_bind"), 2, Arc::clone(&seen))];
        let first_only: &[u8] = b"boot\nsc=irq_bind task=5\n";
        drain_stream(Some(first_only), &captured, &markers, None).expect("drain first marker");
        assert!(
            !seen.load(Ordering::Acquire),
            "one occurrence must not satisfy a two-occurrence marker"
        );
        let second: &[u8] = b"more\nsc=irq_bind task=8\n";
        drain_stream(Some(second), &captured, &markers, None).expect("drain second marker");
        assert!(seen.load(Ordering::Acquire));
    }

    /// However the log arrives, a marker's count is the whole log's
    /// left-to-right, non-overlapping one — a match split across reads, one
    /// ending where the next begins, and a log holding multi-byte text.
    #[test]
    fn a_marker_counted_a_read_at_a_time_matches_the_whole_logs_count() {
        let cases: [(&str, &str); 5] = [
            ("boot\nsc=irq_bind\nsc=irq_bind\n", "sc=irq_bind"),
            ("aaaaaaa", "aa"),
            ("abababab", "abab"),
            ("\u{fffd}ready\u{fffd}\u{fffd}ready", "ready"),
            ("no marker here at all", "absent"),
        ];
        for (text, marker) in cases {
            for split in 1..=text.len() {
                let mut log = String::new();
                let mut progress = MarkerProgress::default();
                for piece in text.as_bytes().chunks(split) {
                    log.push_str(&String::from_utf8_lossy(piece));
                    progress.advance(&log, marker);
                }
                assert_eq!(
                    progress.found,
                    log.matches(marker).count(),
                    "{marker:?} in {log:?} read {split} bytes at a time"
                );
            }
        }
    }

    /// A pass leaves the next one no earlier than a match could still begin,
    /// so a marker that never arrives costs each read only its own bytes.
    #[test]
    fn a_pass_that_finds_nothing_resumes_at_the_logs_end() {
        let marker = "never printed";
        let log = "x".repeat(100_000);
        let mut progress = MarkerProgress::default();
        progress.advance(&log, marker);
        assert_eq!(progress.found, 0);
        assert_eq!(progress.resume, log.len() - (marker.len() - 1));
    }

    /// Serial output as the guest's pipe delivers it: in arbitrary pieces.
    struct Pieces<'a>(Vec<&'a [u8]>);

    impl Read for Pieces<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let piece = self.0.remove(0);
            buf[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }

    fn watched(pieces: Vec<&[u8]>) -> FatalWatch {
        let watch = FatalWatch::new();
        drain_stream(
            Some(Pieces(pieces)),
            &Mutex::new(String::new()),
            &[],
            Some(&watch),
        )
        .expect("drain");
        watch
    }

    #[test]
    fn a_fatal_record_split_across_reads_is_kept_once_its_line_completes() {
        let watch = watched(vec![
            b"boot\n[ERROR] id=40",
            b"11 fatal kernel fault cpu=0 syndrome=0x0000000002000000\r\nafter\n",
        ]);
        assert_eq!(
            watch.record(),
            Some("[ERROR] id=4011 fatal kernel fault cpu=0 syndrome=0x0000000002000000")
        );
    }

    #[test]
    fn a_record_behind_a_coloured_level_tag_and_a_stamp_is_kept() {
        let watch = watched(vec![
            b"[  1.250] [\x1b[1;31mERROR\x1b[0m] id=4010 kernel panic cpu=1 file=x line=2\n",
        ]);
        assert!(watch
            .record()
            .is_some_and(|record| record.contains("id=4010 kernel panic")));
    }

    #[test]
    fn prose_and_other_records_are_not_fatal() {
        assert!(FATAL_RECORDS.iter().all(|record| record.id.0 != 4013));
        let watch = watched(vec![
            b"==================== TAIRiX KERNEL FAULT ====================\n",
            b"[tairix-kernel] a line quoting id=4011 in prose\n",
            b"[ERROR] id=4013 fatal-looking but another record\n",
            b"[ERROR] id=4011 with no line end yet",
        ]);
        assert_eq!(watch.record(), None);
    }

    #[test]
    fn every_fatal_record_ends_a_run() {
        for fatal in FATAL_RECORDS {
            let line = format!("[ERROR] id={} {} cpu=0\n", fatal.id.0, fatal.message);
            let watch = watched(vec![line.as_bytes()]);
            assert_eq!(watch.record(), Some(line.trim_end()));
        }
    }

    /// The platform page's `Fatal` outcome names every record that ends a run.
    #[test]
    fn the_fatal_outcome_documents_every_fatal_record() {
        const PAGE: &str = include_str!("../../../docs/src/platform/x86_64.md");
        let (_, rest) = PAGE
            .split_once("\n- `Fatal` —")
            .expect("the page documents the Fatal outcome");
        let bullet = rest.split_once("\n- ").map_or(rest, |(bullet, _)| bullet);
        for fatal in FATAL_RECORDS {
            let id = format!("`id={}`", fatal.id.0);
            assert!(bullet.contains(&id), "the Fatal outcome omits {id}");
        }
    }

    #[test]
    fn the_first_fatal_record_is_the_one_kept() {
        let watch = watched(vec![
            b"[ERROR] id=4011 fatal kernel fault cpu=0\n[ERROR] id=4010 kernel panic cpu=0\n",
        ]);
        assert_eq!(
            watch.record(),
            Some("[ERROR] id=4011 fatal kernel fault cpu=0")
        );
    }

    #[test]
    fn a_fatal_record_ends_the_run_as_a_fatal_outcome() {
        let spec = Spec::for_aarch64_kernel("/tmp/k");
        let cpus = CpuState {
            summary: String::from("CPU#0\n"),
            stacks: String::from("--- CPU#0 stack from 0x0000000000001000 ---\n"),
        };
        let outcome = outcome_from_done(
            DoneReason::Fatal {
                record: String::from("[ERROR] id=4011 fatal kernel fault"),
                cpu_state: cpus.clone(),
            },
            &spec,
            String::from("boot\n"),
        );
        assert!(!outcome.is_pass());
        assert_eq!(outcome.serial(), "boot\n");
        assert!(matches!(
            outcome,
            Outcome::Fatal { ref record, ref cpu_state, .. }
                if record == "[ERROR] id=4011 fatal kernel fault" && *cpu_state == cpus
        ));
    }

    /// The whole report is the summary, then the stacks.
    #[test]
    fn a_cpu_state_displays_its_summary_then_its_stacks() {
        let cpus = CpuState {
            summary: String::from("CPU#0\n"),
            stacks: String::from("--- CPU#0 stack ---\n"),
        };
        assert_eq!(cpus.to_string(), "CPU#0\n--- CPU#0 stack ---\n");
    }

    #[test]
    fn with_typed_keys_records_the_script_and_clamps_occurrences() {
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_typed_keys("armed", 0, "root\n")
            .with_typed_keys("db loaded", 1, "g\n");
        assert_eq!(s.input_typing.len(), 2, "steps append in order");
        let t = &s.input_typing[0];
        assert_eq!(t.ready_marker, "armed");
        assert_eq!(t.ready_occurrences, 1, "occurrences clamp at >= 1");
        assert_eq!(t.keys, TypedKeys::Text("root\n".into()));
        let t = &s.input_typing[1];
        assert_eq!(t.ready_marker, "db loaded");
        assert_eq!(t.ready_occurrences, 1);
        assert_eq!(t.keys, TypedKeys::Text("g\n".into()));
    }

    /// Named keys join the one ordered script, so a function key lands
    /// exactly where it was scripted between two pieces of typed text.
    #[test]
    fn named_keys_join_the_one_ordered_script() {
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_typed_keys("prompt", 1, "go\n")
            .with_named_keys("drawn", 0, &[NamedKey::F11, NamedKey::Escape])
            .with_typed_keys("restored", 1, "q");
        let keys: Vec<&TypedKeys> = s.input_typing.iter().map(|t| &t.keys).collect();
        assert_eq!(
            keys,
            [
                &TypedKeys::Text("go\n".into()),
                &TypedKeys::Named(vec![NamedKey::F11, NamedKey::Escape]),
                &TypedKeys::Text("q".into()),
            ]
        );
        assert_eq!(s.input_typing[1].ready_occurrences, 1);
    }

    /// Each named key is sent by the name QEMU's `sendkey` knows it by; text
    /// maps as it always has.
    #[test]
    fn named_keys_are_sent_by_their_qemu_names() {
        let keys = [
            (NamedKey::F11, "f11"),
            (NamedKey::Escape, "esc"),
            (NamedKey::CaptureScreen, "meta_l-shift-3"),
            (NamedKey::CaptureBar, "meta_l-shift-5"),
            (NamedKey::Right, "right"),
            (NamedKey::Enter, "ret"),
        ];
        let named = TypedKeys::Named(keys.iter().map(|&(key, _)| key).collect());
        assert_eq!(named.len(), keys.len());
        for (index, (_, name)) in keys.iter().enumerate() {
            assert_eq!(named.key(index), Some(Ok((*name).into())), "{name}");
        }
        assert_eq!(named.key(keys.len()), None);
        let text = TypedKeys::Text("q\n".into());
        assert_eq!(
            (text.key(0), text.key(1)),
            (Some(Ok("q".into())), Some(Ok("ret".into())))
        );
    }

    /// A key, like a click, waits for a dump keyed before it: sent while the
    /// dump is still being taken, it could change the frame the dump was keyed
    /// on.
    #[test]
    fn a_typed_key_waits_for_a_pending_dump() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let dump =
            std::env::temp_dir().join(format!("tairix-qemu-keydump-{}.ppm", std::process::id()));
        let _ = std::fs::remove_file(&dump);
        let spec = Spec::for_aarch64_kernel("/kernel")
            .with_screendump("shown", 1, &dump)
            .with_named_keys("shown", 1, &[NamedKey::F11]);
        let socket = ReservedSocket::reserve("keydump").expect("a socket path");
        let listener = UnixListener::bind(socket.path()).expect("the monitor binds");
        let seen = || Arc::new(AtomicBool::new(true));
        let (typing, dumps) = ([seen()], [seen()]);
        let key = AtomicBool::new(false);
        let markers = InjectionMarkers {
            key: &key,
            typing: &typing,
            pointer: &[],
            screendump: &dumps,
            monitor: &[],
        };
        let mut state = InjectionState::new(&spec, Servers::default());

        state.drive(&spec, Some(&socket), &markers).expect("drives");
        let (mut peer, _) = listener.accept().expect("the runner connected");
        peer.set_read_timeout(Some(Duration::from_millis(200)))
            .expect("a read timeout");
        let sent = |peer: &mut std::os::unix::net::UnixStream| {
            let mut buf = [0u8; 256];
            let n = peer.read(&mut buf).unwrap_or(0);
            String::from_utf8_lossy(&buf[..n]).into_owned()
        };
        let first = sent(&mut peer);
        assert!(
            first.contains("screendump"),
            "the dump goes first: {first:?}"
        );
        assert!(!first.contains("sendkey"), "the key waited: {first:?}");

        // Still unverified: the key stays held.
        state.drive(&spec, Some(&socket), &markers).expect("drives");
        std::fs::write(&dump, b"P6\n1 1\n255\n\0\0\0").expect("the dump lands");
        state
            .drive(&spec, Some(&socket), &markers)
            .expect("verifies the dump");
        state
            .drive(&spec, Some(&socket), &markers)
            .expect("sends the key");
        let then = sent(&mut peer);
        assert!(
            then.contains("sendkey f11"),
            "the key follows the dump: {then:?}"
        );
        let _ = std::fs::remove_file(&dump);
    }

    /// A screen OpenGL draws is read through its VNC server and never asked of
    /// the monitor, a key waits for it as it does for any other dump, and one
    /// that cannot be read fails the run rather than leaving it to its deadline.
    #[test]
    fn a_screen_opengl_draws_is_dumped_through_its_vnc_server() {
        use std::os::unix::net::UnixListener;

        let dump =
            std::env::temp_dir().join(format!("tairix-qemu-view-{}.ppm", std::process::id()));
        let _ = std::fs::remove_file(&dump);
        let spec = Spec::for_aarch64_kernel("/kernel")
            .with_screendump("shown", 1, &dump)
            .with_named_keys("shown", 1, &[NamedKey::F11]);
        let seen = || Arc::new(AtomicBool::new(true));
        let (typing, dumps) = ([seen()], [seen()]);
        let key = AtomicBool::new(false);
        let markers = InjectionMarkers {
            key: &key,
            typing: &typing,
            pointer: &[],
            screendump: &dumps,
            monitor: &[],
        };
        // Drive until the dump is taken or refused: the reading is a thread's.
        let taken = |says: Vec<u8>| {
            let viewer = ReservedSocket::reserve("view").expect("a socket path");
            let path = viewer.path().to_owned();
            let server = UnixListener::bind(&path).expect("the server binds");
            let serving = std::thread::spawn(move || {
                let (mut peer, _) = server.accept().expect("the runner connected");
                // One that hangs up early leaves the runner nothing to write to.
                let _ = peer.write_all(&says);
                peer
            });
            let servers = Servers {
                control: None,
                viewer: Some(viewer),
            };
            let mut state = InjectionState::new(&spec, servers);
            let refused = loop {
                // No monitor is there: asking one for the dump, or sending the key
                // while the dump is pending, would be an error of its own.
                match state.drive(&spec, None, &markers) {
                    Ok(()) => std::thread::yield_now(),
                    Err(refused) => break refused,
                }
            };
            // One the runner never came to is still waiting for someone.
            let _ = std::os::unix::net::UnixStream::connect(&path);
            drop(serving.join());
            (state.dump_step, refused)
        };

        let (step, then) = taken(vnc::tests::all_of([1, 2, 3]));
        assert_eq!(step, 1, "{then}");
        assert!(then.contains("typed-text"), "the key follows it: {then}");
        let image = std::fs::read(&dump).expect("the dump");
        let image = screendump::parse_ppm(&image).expect("a whole image");
        assert_eq!((image.width, image.height), (3, 2));
        assert_eq!(image.pixels, [1, 2, 3].repeat(6));
        let _ = std::fs::remove_file(&dump);

        let (step, refused) = taken(b"RFB 003.003\n".to_vec());
        assert_eq!(step, 0);
        assert!(refused.contains("screendump over VNC failed"), "{refused}");
    }

    /// How a [`fake_monitor`] answers one command, after echoing it as QEMU
    /// does.
    enum Answer {
        /// The reply, then a prompt.
        Reply(String),
        /// The start of a reply, then a pause longer than a read slice, then
        /// the rest and a prompt.
        Pause(String, String),
        /// The start of a reply, then the monitor goes away.
        HangUp(String),
    }

    /// A fake human monitor on `socket`, framed as QEMU's is: a banner and
    /// prompt as the runner connects, then for each command its echo — with
    /// the line redraw QEMU writes — and `answer`'s reply. Joins to the
    /// commands it was sent.
    fn fake_monitor(
        socket: &ReservedSocket,
        answer: impl Fn(&str) -> Answer + Send + 'static,
    ) -> std::thread::JoinHandle<String> {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let listener = UnixListener::bind(socket.path()).expect("the monitor binds");
        std::thread::spawn(move || {
            let (peer, _) = listener.accept().expect("the runner connected");
            let mut out = peer.try_clone().expect("a second handle");
            let mut say = |text: &str| out.write_all(text.replace('\n', "\r\n").as_bytes());
            say(&format!("QEMU monitor\n{MONITOR_PROMPT}")).expect("the banner");
            let mut asked = String::new();
            for line in BufReader::new(peer).lines() {
                let Ok(line) = line else { break };
                asked.push_str(&line);
                asked.push('\n');
                let echo = format!("{line}\x1b[K\n");
                let said = match answer(&line) {
                    Answer::Reply(reply) => say(&format!("{echo}{reply}{MONITOR_PROMPT}")),
                    Answer::Pause(start, rest) => say(&format!("{echo}{start}")).and_then(|()| {
                        std::thread::sleep(MONITOR_READ_SLICE * 2);
                        say(&format!("{rest}{MONITOR_PROMPT}"))
                    }),
                    Answer::HangUp(start) => {
                        let _ = say(&format!("{echo}{start}"));
                        break;
                    }
                };
                if said.is_err() {
                    break;
                }
            }
            asked
        })
    }

    /// A one-core guest stopped with its stack pointer at `RSP`.
    fn one_core(command: &str) -> Answer {
        Answer::Reply(String::from(match command {
            "info cpus" => "* CPU #0: thread_id=1\n",
            "info registers -a" => "CPU#0\nRSP=ffffffff811aed78\n",
            dump if dump.starts_with("x /") => "ffffffff811aed78: 0xffffffff80100000\n",
            _ => "",
        }))
    }

    /// The CPU report a runner takes over `socket`, with no kernel image to
    /// name code from.
    fn report_over(socket: &ReservedSocket, fault: Option<FaultSite>) -> CpuState {
        let mut state =
            InjectionState::new(&Spec::for_aarch64_kernel("/kernel"), Servers::default());
        state.cpu_report(Some(socket), Path::new("/nonexistent/kernel"), fault)
    }

    /// Each command's reply is its own, its echo dropped: what the stop and
    /// the register dump printed is the summary, and each core's stack, read
    /// through that core, is the bulk.
    #[test]
    fn a_core_s_stack_is_read_after_its_registers() {
        let socket = ReservedSocket::reserve("stackdiag").expect("a socket path");
        let monitor = fake_monitor(&socket, one_core);
        let report = report_over(&socket, None);
        assert_eq!(
            monitor.join().expect("the monitor ends"),
            format!(
                "stop\ninfo cpus\ninfo registers -a\ncpu 0\nx /{STACK_DUMP_WORDS}gx 0xffffffff811aed78\n"
            )
        );
        assert_eq!(
            report.summary,
            "* CPU #0: thread_id=1\nCPU#0\nRSP=ffffffff811aed78\n"
        );
        assert_eq!(
            report.stacks,
            "--- CPU#0 stack from 0xffffffff811aed78 ---\nffffffff811aed78: 0xffffffff80100000\n"
        );
    }

    /// The stack a fatal record names is read too, through the CPU the
    /// record names, after every core's own.
    #[test]
    fn the_faulting_stack_is_read_through_the_cpu_the_record_names() {
        let socket = ReservedSocket::reserve("faultdiag").expect("a socket path");
        let monitor = fake_monitor(&socket, one_core);
        let fault = FaultSite {
            cpu: Some(1),
            sp: 0x4000_0f00,
        };
        let report = report_over(&socket, Some(fault));
        let asked = monitor.join().expect("the monitor ends");
        assert!(
            asked.ends_with(&format!("cpu 1\nx /{STACK_DUMP_WORDS}gx 0x40000f00\n")),
            "{asked}"
        );
        assert!(
            report.stacks.ends_with(
                "--- the faulting stack from 0x0000000040000f00 ---\n\
                 ffffffff811aed78: 0xffffffff80100000\n"
            ),
            "{}",
            report.stacks
        );
    }

    /// A reply that pauses for longer than a read slice is still read to its
    /// prompt, not cut at the silence and handed to the next command.
    #[test]
    fn a_reply_that_pauses_is_read_to_its_prompt() {
        let socket = ReservedSocket::reserve("pausediag").expect("a socket path");
        let monitor = fake_monitor(&socket, |command| match command {
            "info registers -a" => Answer::Pause(
                String::from("CPU#0\n"),
                String::from("RSP=ffffffff811aed78\n"),
            ),
            other => one_core(other),
        });
        let report = report_over(&socket, None);
        monitor.join().expect("the monitor ends");
        assert!(
            report.summary.ends_with("CPU#0\nRSP=ffffffff811aed78\n"),
            "{}",
            report.summary
        );
        assert!(report
            .stacks
            .ends_with("ffffffff811aed78: 0xffffffff80100000\n"));
    }

    /// An injection's echo is dropped, so a later reply is the later
    /// command's alone.
    #[test]
    fn an_injection_s_echo_never_reaches_a_later_reply() {
        let socket = ReservedSocket::reserve("echodiag").expect("a socket path");
        let monitor = fake_monitor(&socket, one_core);
        let mut state =
            InjectionState::new(&Spec::for_aarch64_kernel("/kernel"), Servers::default());
        for key in ["a", "b", "ret"] {
            state
                .send(Some(&socket), "key", &format!("sendkey {key}"))
                .expect("the key is sent");
        }
        let report = state.cpu_report(Some(&socket), Path::new("/nonexistent/kernel"), None);
        drop(state);
        assert!(monitor
            .join()
            .expect("the monitor ends")
            .starts_with("sendkey a\nsendkey b\nsendkey ret\nstop\n"));
        assert_eq!(
            report.summary,
            "* CPU #0: thread_id=1\nCPU#0\nRSP=ffffffff811aed78\n"
        );
    }

    /// A monitor that goes away mid-reply has what it said kept, marked as cut
    /// short, and nothing later is read as though it answered.
    #[test]
    fn a_monitor_that_hangs_up_mid_reply_is_still_read() {
        let socket = ReservedSocket::reserve("cutdiag").expect("a socket path");
        let monitor = fake_monitor(&socket, |command| match command {
            "info registers -a" => Answer::HangUp(String::from("CPU#0\nRSP=ffffffff811aed78\n")),
            other => one_core(other),
        });
        let report = report_over(&socket, None);
        monitor.join().expect("the monitor ends");
        assert_eq!(
            report.summary,
            "* CPU #0: thread_id=1\nCPU#0\nRSP=ffffffff811aed78\n\
             --- the reply was cut short: the monitor closed ---\n"
        );
        assert_eq!(
            report.stacks,
            "--- CPU#0 stack from 0xffffffff811aed78 ---\nunavailable: the monitor closed\n"
        );
    }

    /// The cause the latch kept is decoded from the bytes the monitor reads at
    /// its symbol, and a read too short to hold one says so.
    #[test]
    fn the_kept_cause_is_read_off_the_stopped_guest() {
        const AT: u64 = 0x4012_3450;
        let kept = tairix_arch_api::fatal::kept_image(&tairix_arch_api::fatal::Cause::Stack(
            tairix_arch_api::fatal::StackCorruption {
                check: tairix_arch_api::fatal::StackCheck::Guard,
                task: 0x2a,
                task_sp: 0x4410_7f00,
                base: 0x4410_0000,
                top: 0x4410_8000,
            },
        ));
        // As QEMU prints an `x /Nxb`: eight bytes a line under each's address.
        let mut dump = String::new();
        for (row, at) in kept.chunks(8).zip((AT..).step_by(8)) {
            let _ = write!(dump, "{at:016x}:");
            for byte in row {
                let _ = write!(dump, " 0x{byte:02x}");
            }
            dump.push('\n');
        }
        let socket = ReservedSocket::reserve("keptdiag").expect("a socket path");
        let short = dump
            .lines()
            .next()
            .map(|line| format!("{line}\n"))
            .unwrap_or_default();
        let monitor = fake_monitor(&socket, move |command| {
            Answer::Reply(if command.ends_with("0x40123450") {
                dump.clone()
            } else if command.ends_with("0x40123458") {
                short.clone()
            } else {
                String::new()
            })
        });
        let mut state =
            InjectionState::new(&Spec::for_aarch64_kernel("/kernel"), Servers::default());
        let deadline = Instant::now() + MONITOR_READ_BUDGET;
        let conn = state.connected(Some(&socket)).expect("the runner connects");
        assert_eq!(
            conn.kept_cause(AT, Some(0), deadline),
            "--- the cause the fatal latch kept: stack check=guard task=0x000000000000002a \
             task_sp=0x0000000044107f00 stack_base=0x0000000044100000 \
             stack_top=0x0000000044108000 ---\n"
        );
        assert_eq!(
            conn.kept_cause(AT + 8, None, deadline),
            "--- the cause the fatal latch kept: unreadable ---\n"
        );
        drop(state);
        let asked = monitor.join().expect("the monitor ends");
        assert_eq!(
            asked,
            format!("cpu 0\nx /{KEPT_BYTES}xb 0x40123450\nx /{KEPT_BYTES}xb 0x40123458\n")
        );
    }

    /// A bound the socket refuses leaves no earlier, longer one in force:
    /// the read takes what has arrived and returns, and a bound it takes
    /// lets reads wait again.
    #[test]
    fn a_refused_read_bound_reads_only_what_has_arrived() {
        let (ours, mut theirs) = UnixStream::pair().expect("a socket pair");
        ours.set_read_timeout(Some(Duration::from_secs(60)))
            .expect("an earlier bound");
        // Zero is refused as invalid on every platform, as macOS refuses any
        // bound on a socket its peer has shut both ways.
        assert!(!bound_reads(&ours, Duration::ZERO).expect("the fallback holds"));
        let started = Instant::now();
        let silent = (&ours)
            .read(&mut [0u8; 1])
            .expect_err("nothing has arrived");
        assert_eq!(silent.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(bound_reads(&ours, Duration::from_secs(60)).expect("a bound it takes"));
        // Sent late, so a read that does not wait finds nothing.
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            theirs.write_all(b"!").expect("the late byte is sent");
        });
        let waited = (&ours).read(&mut [0u8; 1]).expect("the read waits");
        assert_eq!(waited, 1);
        late.join().expect("the sender ends");
    }

    /// A socket that refuses a read timeout is read without waiting, so a
    /// monitor that never answers cannot hold a reply's read forever.
    #[test]
    fn a_read_that_cannot_be_bounded_never_waits() {
        use std::os::unix::net::UnixListener;

        let socket = ReservedSocket::reserve("unboundeddiag").expect("a socket path");
        let listener = UnixListener::bind(socket.path()).expect("the monitor binds");
        let (release, held) = std::sync::mpsc::channel::<()>();
        let monitor = std::thread::spawn(move || {
            let (_peer, _) = listener.accept().expect("the runner connected");
            let _ = held.recv();
        });
        let mut state =
            InjectionState::new(&Spec::for_aarch64_kernel("/kernel"), Servers::default());
        let conn = state.connected(Some(&socket)).expect("the runner connects");
        // Refused as macOS refuses it on a socket its peer has shut both ways.
        conn.read_slice = Duration::ZERO;
        let asked = Instant::now();
        let deadline = asked + Duration::from_secs(60);
        assert_eq!(
            conn.ask(&["info registers -a"], deadline),
            Err(String::from(
                "unavailable: the monitor did not answer in time\n"
            ))
        );
        // Reading what has arrived takes microseconds; only a read that waited
        // for more would come near the deadline.
        assert!(asked.elapsed() < Duration::from_secs(30));
        drop(release);
        monitor.join().expect("the monitor ends");
    }

    /// A prompt split between two reads is counted once, and a mismatch
    /// restarts the match at the byte that broke it.
    #[test]
    fn a_prompt_split_across_reads_is_counted_once() {
        let mut scan = PromptScan::default();
        assert_eq!(scan.count(b"stop\r\n(qe"), 0);
        assert_eq!(scan.count(b"mu) info cpus\r\n"), 1);
        assert_eq!(scan.count(b"((qemu) (qemu"), 1);
        assert_eq!(scan.count(b") "), 1);
    }

    /// The scan's restart rule holds only while no proper prefix of the prompt
    /// is also a suffix of it.
    #[test]
    fn the_prompt_has_no_border() {
        let prompt = MONITOR_PROMPT.as_bytes();
        for len in 1..prompt.len() {
            assert_ne!(prompt[..len], prompt[prompt.len() - len..], "{len}");
        }
    }

    /// Each target's register dump names its stack pointer its own way, and
    /// each core's is found under its own header; a register whose name only
    /// ends in `SP` is not taken for it.
    #[test]
    fn each_core_s_stack_pointer_is_read_from_its_register_dump() {
        let x86 = "CPU#0\nRBP=ffffffff811aed80 RSP=ffffffff811aed78\n\
                   CPU#1\nRSI=0000000000000002 RSP=ffff800000123450\n";
        assert_eq!(
            stack_pointers(x86),
            [(0, 0xffff_ffff_811a_ed78), (1, 0xffff_8000_0012_3450)]
        );
        let aarch64 = "CPU#0\n PC=ffff000040081000 X00=0000000000000000\n\
                       X29=ffff000041000000 X30=ffff000040082000  SP=ffff000041000f00\n";
        assert_eq!(stack_pointers(aarch64), [(0, 0xffff_0000_4100_0f00)]);
        let riscv64 = "CPU#0\n pc       0000000080200000\n x2/sp    ffffffc000123000\n";
        assert_eq!(stack_pointers(riscv64), [(0, 0xffff_ffc0_0012_3000)]);
        assert!(stack_pointers("CPU#0\nSP_EL0=0000000000001000 WSP=0000000000002000\n").is_empty());
        assert!(
            stack_pointers("RSP=ffffffff811aed78\n").is_empty(),
            "a pointer under no core's header names no core"
        );
    }

    /// A fatal record names the stack the failing code ran on and the CPU to
    /// read it through; one that names no stack of its own adds nothing.
    #[test]
    fn a_fatal_record_names_the_stack_the_failure_ran_on() {
        assert_eq!(
            fault_site(
                "[ERROR] id=4011 fatal kernel fault cpu=0 fault_pc=0x0000000000000003 \
                 fault_sp=0xffffffff811b9a88 root=0x0000000000102000"
            ),
            Some(FaultSite {
                cpu: Some(0),
                sp: 0xffff_ffff_811b_9a88
            })
        );
        assert_eq!(
            fault_site(
                "[ERROR] id=4012 kernel stack corrupt cpu=2 check=guard task=0x000000000000002a \
                 task_sp=0xffff800000107f00 stack_base=0xffff800000100000 \
                 stack_top=0xffff800000108000"
            ),
            Some(FaultSite {
                cpu: Some(2),
                sp: 0xffff_8000_0010_7f00
            })
        );
        // A processor the port could not number is no vCPU index.
        assert_eq!(
            fault_site("[ERROR] id=4011 fatal kernel fault apic_id=3 fault_sp=0xffffffc000123000"),
            Some(FaultSite {
                cpu: None,
                sp: 0xffff_ffc0_0012_3000
            })
        );
        assert_eq!(
            fault_site("[ERROR] id=4011 fatal kernel fault cpu=0 fault_sp=null"),
            None
        );
        assert_eq!(fault_site("[ERROR] id=4010 kernel panic cpu=0"), None);
        // A bare record's first cause may have run on another CPU, which the
        // record does not name.
        assert_eq!(
            fault_site(
                "[ERROR] id=4010 kernel panic (nested — re-entered the fatal-report path) \
                 cpu=0 file=null line=0 column=0 first=fault first_fault_sp=0xffffffff811b9a88"
            ),
            None
        );
    }

    /// One that hangs up without answering is reported as closed, not as the
    /// error a refused socket option would name.
    #[test]
    fn a_monitor_that_hangs_up_without_answering_is_reported_closed() {
        use std::os::unix::net::UnixListener;

        let socket = ReservedSocket::reserve("hangdiag").expect("a socket path");
        let listener = UnixListener::bind(socket.path()).expect("the monitor binds");
        let monitor = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("the runner connected");
            peer.shutdown(std::net::Shutdown::Write).expect("hangs up");
            let mut asked = String::new();
            peer.read_to_string(&mut asked).expect("the commands");
            asked
        });
        let report = report_over(&socket, None);
        assert_eq!(monitor.join().expect("the monitor ends"), "");
        assert_eq!(
            report,
            CpuState::unavailable(String::from("unavailable: the monitor closed\n"))
        );
    }

    /// A key and a click read their own flag before the dump's, so the drain
    /// must raise a dump's flag before theirs: raised after, a drain
    /// descheduled between the two let either overtake the dump it waited on.
    #[test]
    fn the_drain_raises_every_dump_before_any_input_it_could_gate() {
        let spec = Spec::for_aarch64_kernel("/kernel")
            .with_named_keys("shown", 1, &[NamedKey::F11])
            .with_pointer_step("shown", 1, PointerAction::Click(MouseButton::Primary))
            .with_screendump("shown", 1, "/tmp/shown.ppm")
            .with_screendump("later", 1, "/tmp/later.ppm");
        let flags = ReadinessFlags::new(&spec);
        let watched = flags.watch_list(&spec);
        let at = |flag: &Arc<AtomicBool>| {
            watched
                .iter()
                .position(|(_, _, seen)| Arc::ptr_eq(seen, flag))
                .expect("every flag is watched")
        };
        let last_dump = flags.screendump.iter().map(at).max();
        let first_input = [&flags.typing[0], &flags.pointer[0]]
            .map(at)
            .into_iter()
            .min();
        assert!(last_dump < first_input, "{last_dump:?} {first_input:?}");
        assert_eq!(watched.len(), 4);
    }

    #[test]
    fn each_pointer_step_attaches_the_device_it_is_delivered_through() {
        let tapped = Spec::for_aarch64_kernel("/kernel").with_pointer_step(
            "ready",
            1,
            PointerAction::Tap { x: 1, y: 2 },
        );
        let pointing = tapped.devices.pointing;
        assert!(pointing.touchscreen && !pointing.mouse);
        let both = tapped.with_pointer_step("ready", 1, PointerAction::Click(MouseButton::Primary));
        assert!(both.devices.pointing.touchscreen && both.devices.pointing.mouse);
    }

    #[test]
    fn a_touch_coordinate_spans_the_screen_edge_to_edge() {
        assert_eq!(touch_axis(0, 1024), 0);
        assert_eq!(touch_axis(1023, 1024), TOUCH_AXIS_MAX);
        assert_eq!(touch_axis(5000, 1024), TOUCH_AXIS_MAX, "past the axis");
        assert_eq!(touch_axis(7, 1), 0, "a one-pixel axis");
        assert_eq!(touch_axis(7, 0), 0, "an empty axis");
        let places: Vec<u32> = (0..1024).map(|pixel| touch_axis(pixel, 1024)).collect();
        assert!(places.windows(2).all(|pair| pair[0] < pair[1]));
    }

    /// A control monitor on its own thread that greets, then answers each of
    /// `commands` commands with `answer` behind an interleaved event, and
    /// hands back what it was sent.
    fn control_monitor(
        commands: usize,
        answer: &'static str,
    ) -> (ReservedSocket, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let socket = ReservedSocket::reserve("tapqmp").expect("a socket path");
        let listener = UnixListener::bind(socket.path()).expect("the monitor binds");
        let monitor = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("the runner connected");
            let mut reader = BufReader::new(stream.try_clone().expect("a reading handle"));
            stream
                .write_all(b"{\"QMP\": {\"version\": {}, \"capabilities\": []}}\n")
                .expect("greets");
            let mut sent = Vec::new();
            for _ in 0..commands {
                let mut line = String::new();
                reader.read_line(&mut line).expect("a command");
                sent.push(line);
                stream
                    .write_all(b"{\"timestamp\": {}, \"event\": \"RESUME\"}\n")
                    .expect("an event");
                stream.write_all(answer.as_bytes()).expect("answers");
            }
            sent
        });
        (socket, monitor)
    }

    /// Drive a one-tap script whose step is ready against `control`,
    /// answering how the drive went and whether the step counts as sent.
    fn drive_one_tap(control: Option<ReservedSocket>) -> (Result<(), String>, bool) {
        let spec = Spec::for_aarch64_kernel("/kernel").with_pointer_step(
            "ready",
            1,
            PointerAction::Tap { x: 3, y: 4 },
        );
        let pointer = [Arc::new(AtomicBool::new(true))];
        let key = AtomicBool::new(false);
        let markers = InjectionMarkers {
            key: &key,
            typing: &[],
            pointer: &pointer,
            screendump: &[],
            monitor: &[],
        };
        let servers = Servers {
            control,
            viewer: None,
        };
        let mut state = InjectionState::new(&spec, servers);
        let driven = state.drive(&spec, None, &markers);
        (driven, state.pointer_done(&spec))
    }

    #[test]
    fn a_tap_negotiates_the_control_monitor_then_touches_and_lifts() {
        let (control, monitor) = control_monitor(3, "{\"return\": {}}\n");
        assert_eq!(drive_one_tap(Some(control)), (Ok(()), true));
        let sent = monitor.join().expect("the monitor saw the tap");
        assert!(sent[0].contains("qmp_capabilities"), "{sent:?}");
        assert!(sent[1].contains(r#""type":"begin""#), "{sent:?}");
        assert!(sent[1].contains(r#""axis":"y","value":4"#), "{sent:?}");
        assert!(sent[2].contains(r#""type":"end""#), "{sent:?}");
    }

    #[test]
    fn a_refused_tap_fails_the_run_with_qemus_reason() {
        let (control, monitor) = control_monitor(
            2,
            "{\"error\": {\"class\": \"GenericError\", \"desc\": \"VM not running\"}}\n",
        );
        let (driven, sent) = drive_one_tap(Some(control));
        let refused = driven.expect_err("the tap was refused");
        assert!(refused.contains("VM not running"), "{refused}");
        assert!(!sent, "a refused step is not sent");
        drop(monitor.join());
    }

    #[test]
    fn a_tap_with_no_touchscreen_fails_rather_than_vanishing() {
        let (driven, sent) = drive_one_tap(None);
        let failed = driven.expect_err("nothing to tap");
        assert!(failed.contains("no touchscreen"), "{failed}");
        assert!(!sent, "the step was not sent");
    }

    #[test]
    fn with_screendump_records_ordered_requests_and_clamps_occurrences() {
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_screendump("presented", 0, "/tmp/d1.ppm")
            .with_screendump("window served", 2, "/tmp/d2.ppm");
        assert_eq!(s.screendumps.len(), 2, "dumps append in order");
        let d = &s.screendumps[0];
        assert_eq!(d.ready_marker, "presented");
        assert_eq!(d.ready_occurrences, 1, "occurrences clamp at >= 1");
        assert_eq!(d.path, PathBuf::from("/tmp/d1.ppm"));
        let d = &s.screendumps[1];
        assert_eq!(d.ready_marker, "window served");
        assert_eq!(d.ready_occurrences, 2);
        assert_eq!(d.path, PathBuf::from("/tmp/d2.ppm"));
    }

    #[test]
    fn with_pointer_step_records_the_ordered_script_and_attaches_the_mouse() {
        let s = Spec::for_aarch64_kernel("/tmp/k")
            .with_pointer_step(
                "presented",
                0,
                PointerAction::Move {
                    dx: -9999,
                    dy: -9999,
                },
            )
            .with_pointer_step("presented", 1, PointerAction::Press(MouseButton::Primary))
            .with_pointer_step("menu open", 1, PointerAction::Release(MouseButton::Primary));
        assert!(
            s.devices.pointing.mouse,
            "a pointer script implies the mouse device"
        );
        assert_eq!(s.pointer_script.len(), 3, "steps append in order");
        let p = &s.pointer_script[0];
        assert_eq!(p.ready_marker, "presented");
        assert_eq!(p.ready_occurrences, 1, "occurrences clamp at >= 1");
        assert_eq!(
            p.action,
            PointerAction::Move {
                dx: -9999,
                dy: -9999
            }
        );
        assert_eq!(
            s.pointer_script[1].action,
            PointerAction::Press(MouseButton::Primary)
        );
        assert_eq!(
            s.pointer_script[2].action,
            PointerAction::Release(MouseButton::Primary)
        );
    }

    #[test]
    fn mouse_button_mask_bits_match_qemus_actual_button_decode() {
        // The bits QEMU actually delivers, *not* the wrong help string
        // ("1=L, 2=M, 4=R"): state bit 0x2 raises the right button and
        // 0x4 the middle. A press ORs its bit in, a release clears only
        // its own, so overlapping holds report faithfully.
        assert_eq!(MouseButton::Primary.mask_bit(), 0x1);
        assert_eq!(MouseButton::Secondary.mask_bit(), 0x2);
        assert_eq!(MouseButton::Middle.mask_bit(), 0x4);
    }

    #[test]
    fn qkeycode_map_covers_the_typed_dialogue_characters() {
        // The exact character classes the interactive verticals type:
        // lowercase words, digits, space, hyphen, the shell's `&&`, and the
        // line terminator.
        assert_eq!(qkeycode_for('a').as_deref(), Ok("a"));
        assert_eq!(qkeycode_for('z').as_deref(), Ok("z"));
        assert_eq!(qkeycode_for('7').as_deref(), Ok("7"));
        assert_eq!(qkeycode_for(' ').as_deref(), Ok("spc"));
        assert_eq!(qkeycode_for('-').as_deref(), Ok("minus"));
        assert_eq!(qkeycode_for('&').as_deref(), Ok("shift-7"));
        assert_eq!(qkeycode_for('\n').as_deref(), Ok("ret"));
        assert_eq!(qkeycode_for('\t').as_deref(), Ok("tab"));
        // The ETX byte types the Ctrl-C job-control chord (`plans/PTY.md`).
        assert_eq!(qkeycode_for('\u{3}').as_deref(), Ok("ctrl-c"));
    }

    #[test]
    fn qkeycode_map_shifts_uppercase_and_shifted_symbols() {
        assert_eq!(qkeycode_for('A').as_deref(), Ok("shift-a"));
        assert_eq!(qkeycode_for('!').as_deref(), Ok("shift-1"));
        assert_eq!(qkeycode_for('_').as_deref(), Ok("shift-minus"));
        assert_eq!(qkeycode_for('?').as_deref(), Ok("shift-slash"));
        assert_eq!(qkeycode_for('"').as_deref(), Ok("shift-apostrophe"));
    }

    #[test]
    fn qkeycode_map_refuses_untypable_characters() {
        // Non-ASCII and control characters have no deterministic key
        // sequence; the run fails rather than typing a corrupted script.
        assert!(qkeycode_for('é').is_err());
        assert!(qkeycode_for('\u{1b}').is_err());
    }

    #[test]
    fn every_printable_ascii_character_is_typable() {
        for b in 0x20u8..=0x7e {
            let c = b as char;
            assert!(
                qkeycode_for(c).is_ok(),
                "printable ASCII {c:?} must have a QKeyCode mapping"
            );
        }
    }

    #[test]
    fn with_virtio_net_dgram_records_the_socket_pair_and_capture_path() {
        let s = Spec::for_riscv64_kernel("/tmp/k").with_virtio_net_dgram(
            "/tmp/net.qemu.sock",
            "/tmp/net.peer.sock",
            "/tmp/cap.pcap",
        );
        assert_eq!(s.net_devices.len(), 1);
        assert_eq!(
            s.net_devices[0].backend,
            NetBackend::Dgram {
                qemu_sock: PathBuf::from("/tmp/net.qemu.sock"),
                peer_sock: PathBuf::from("/tmp/net.peer.sock"),
            }
        );
        assert_eq!(s.net_devices[0].pcap, Some(PathBuf::from("/tmp/cap.pcap")));
    }

    /// An interactive session's interface is user-mode-backed, MAC-pinned
    /// (its guest binds the interface by `match.mac`), and deliberately
    /// uncaptured — a session runs as long as a human keeps it open, so a
    /// pcap of it would grow without bound.
    #[test]
    fn with_virtio_net_user_pins_the_mac_and_captures_nothing() {
        let s = Spec::for_aarch64_kernel("/tmp/k").with_virtio_net_user("52:54:00:12:34:56");
        assert_eq!(s.net_devices.len(), 1);
        assert_eq!(s.net_devices[0].backend, NetBackend::User);
        assert_eq!(s.net_devices[0].mac.as_deref(), Some("52:54:00:12:34:56"));
        assert_eq!(s.net_devices[0].pcap, None);
    }

    #[test]
    fn reserved_socket_paths_fit_the_unix_socket_bound() {
        // The bound is what makes a wire bindable on every host: a name built
        // from a long test-binary name overflowed `sun_path` under macOS's
        // 49-byte temp directory, and did so only for the longest-named
        // tests, which read like a per-test mystery rather than a naming bug.
        for role in ["mon", "net0q", "net0p", "net1q", "net1p"] {
            let sock = ReservedSocket::reserve(role).expect("reserve");
            let len = sock.path().as_os_str().len();
            assert!(
                len < SOCKET_PATH_MAX,
                "{} is {len} bytes, over the {SOCKET_PATH_MAX}-byte bound",
                sock.path().display()
            );
        }
    }

    #[test]
    fn reserved_socket_paths_are_unique_within_a_process() {
        // Concurrent runs in one process (the soak) must never share a wire.
        let a = ReservedSocket::reserve("net0p").expect("reserve");
        let b = ReservedSocket::reserve("net0p").expect("reserve");
        assert_ne!(a.path(), b.path());
    }

    #[test]
    fn dropping_a_reserved_socket_removes_its_file() {
        let sock = ReservedSocket::reserve("droptest").expect("reserve");
        let path = sock.path().to_path_buf();
        std::fs::write(&path, b"").expect("create socket stand-in");
        assert!(path.exists());
        drop(sock);
        assert!(!path.exists(), "a run leaves no stray socket behind");
    }

    #[test]
    fn net_interfaces_accumulate_in_declaration_order() {
        let s = Spec::for_x86_64_kernel("/tmp/k")
            .with_virtio_net_dgram("/tmp/a.qemu.sock", "/tmp/a.peer.sock", "/tmp/a.pcap")
            .with_virtio_net_dgram("/tmp/b.qemu.sock", "/tmp/b.peer.sock", "/tmp/b.pcap");
        assert_eq!(s.net_devices.len(), 2);
        let sock = |dev: &NetDevice| match &dev.backend {
            NetBackend::Dgram { qemu_sock, .. } => qemu_sock.clone(),
            NetBackend::User => panic!("expected a dgram wire"),
        };
        assert_eq!(sock(&s.net_devices[0]), PathBuf::from("/tmp/a.qemu.sock"));
        assert_eq!(sock(&s.net_devices[1]), PathBuf::from("/tmp/b.qemu.sock"));
    }

    #[test]
    fn netdev_arg_renders_both_socket_paths_for_a_dgram_wire() {
        let dev = NetDevice {
            backend: NetBackend::Dgram {
                qemu_sock: PathBuf::from("/tmp/net7.qemu.sock"),
                peer_sock: PathBuf::from("/tmp/net7.peer.sock"),
            },
            pcap: None,
            mac: None,
        };
        assert_eq!(
            netdev_arg(7, &dev),
            OsString::from(
                "dgram,id=net7,local.type=unix,local.path=/tmp/net7.qemu.sock,\
                 remote.type=unix,remote.path=/tmp/net7.peer.sock"
            )
        );
    }

    /// The user-mode backend names **both** address families.
    ///
    /// QEMU defaults them on only while neither is mentioned: naming just
    /// one turns the other off. An earlier `ipv6=on` on its own therefore
    /// left the guest with no IPv4 at all — every DISCOVER unanswered, no
    /// diagnostic from either side — while its SLAAC address came up
    /// normally and made the interface look healthy. Both or neither; this
    /// pins both.
    #[test]
    fn netdev_arg_names_both_address_families_on_the_user_backend() {
        let dev = NetDevice {
            backend: NetBackend::User,
            pcap: None,
            mac: None,
        };
        let arg = netdev_arg(3, &dev);
        assert_eq!(arg, OsString::from("user,id=net3,ipv4=on,ipv6=on"));
        let rendered = arg.to_string_lossy();
        assert!(
            rendered.contains("ipv4=on") && rendered.contains("ipv6=on"),
            "naming one family without the other disables that other"
        );
    }

    #[test]
    fn net_device_arg_renders_driver_mac_and_extra() {
        let base = NetDevice {
            backend: NetBackend::Dgram {
                qemu_sock: PathBuf::from("/tmp/n.qemu.sock"),
                peer_sock: PathBuf::from("/tmp/n.peer.sock"),
            },
            pcap: None,
            mac: None,
        };
        // No MAC: just the driver and netdev id (plus any extra suffix).
        assert_eq!(
            net_device_arg("virtio-net-pci", 0, &base, ",disable-legacy=on"),
            OsString::from("virtio-net-pci,netdev=net0,disable-legacy=on")
        );
        // A pinned MAC is threaded verbatim, before the extra suffix.
        let mac = NetDevice {
            mac: Some("52:54:00:00:00:15".into()),
            ..base
        };
        assert_eq!(
            net_device_arg("virtio-net-device", 1, &mac, ""),
            OsString::from("virtio-net-device,netdev=net1,mac=52:54:00:00:00:15")
        );
    }

    #[test]
    fn with_virtio_net_dgram_mac_pins_the_device_mac() {
        let s = Spec::for_riscv64_kernel("/tmp/k").with_virtio_net_dgram_mac(
            "/tmp/a.qemu.sock",
            "/tmp/a.peer.sock",
            "/tmp/a.pcap",
            "52:54:00:00:00:15",
        );
        assert_eq!(s.net_devices.len(), 1);
        assert_eq!(s.net_devices[0].mac.as_deref(), Some("52:54:00:00:00:15"));
    }

    #[test]
    fn missing_backing_image_returns_not_found_before_spawning_qemu() {
        // Plant a real (empty) kernel file so the failure is attributable
        // to the missing backing image, not to a missing kernel.
        let kernel =
            std::env::temp_dir().join(format!("tairix-qemu-kernel-{}.elf", std::process::id()));
        std::fs::write(&kernel, b"\x7fELF").expect("write placeholder kernel");
        let s = Spec::for_x86_64_kernel(kernel).with_virtio_blk("/definitely/not/a/real/disk.img");
        let err = Runner::run(&s, &Direct).expect_err("missing backing image should fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// A Raspberry Pi 4 with no tree or no card, or asked for something its
    /// model has nowhere to attach, is refused before QEMU starts.
    #[test]
    fn a_raspberry_pi_4_that_could_not_boot_as_asked_is_refused() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let nowhere = || PathBuf::from("/definitely/not/here");
        let board = |tree: PathBuf, card: PathBuf| aarch64::RaspberryPi4 {
            tree,
            card,
            elf: here.clone(),
        };
        let refusal = |spec: &Spec| validate_boot_inputs(spec).map_err(|e| e.kind());
        let whole = || Spec::for_raspberry_pi_4(&here, board(here.clone(), here.clone()));
        assert_eq!(refusal(&whole()), Ok(()));
        for missing in [
            board(nowhere(), here.clone()),
            board(here.clone(), nowhere()),
        ] {
            let spec = Spec::for_raspberry_pi_4(&here, missing);
            assert_eq!(refusal(&spec), Err(io::ErrorKind::NotFound));
        }
        for asked in [
            whole().with_virtio_blk(&here),
            whole().with_crypto_accelerator(),
            Spec {
                arch: Arch::Riscv64,
                ..whole()
            },
        ] {
            assert_eq!(refusal(&asked), Err(io::ErrorKind::Unsupported));
        }
    }

    #[test]
    fn qemu_binary_name_is_arch_specific() {
        assert_eq!(Arch::X86_64.qemu_binary(), "qemu-system-x86_64");
        assert_eq!(Arch::Riscv64.qemu_binary(), "qemu-system-riscv64");
    }

    #[test]
    fn spec_for_riscv64_defaults_are_architecture_neutral() {
        let s = Spec::for_riscv64_kernel("/tmp/k");
        assert_eq!(s.arch, Arch::Riscv64);
        assert_eq!(s.cpus, 1);
        assert_eq!(s.timeout, Duration::from_secs(60));
        assert!(s.block_devices.is_empty());
        assert!(s.extra_args.is_empty());
    }

    #[test]
    fn missing_riscv64_kernel_returns_not_found() {
        let s = Spec::for_riscv64_kernel("/definitely/not/a/real/path");
        let err = Runner::run(&s, &Direct).expect_err("missing kernel should fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn isa_debug_exit_constants_match_x86_64_module() {
        // `crate::ISA_DEBUG_EXIT_IOPORT` is a re-export of the canonical
        // value in the per-arch module; the kernel side reaches for the
        // top-level path. A drift between the two halves would silently
        // break the test-result protocol.
        assert_eq!(ISA_DEBUG_EXIT_IOPORT, x86_64::ISA_DEBUG_EXIT_IOPORT);
        assert_eq!(ISA_DEBUG_EXIT_IOSIZE, x86_64::ISA_DEBUG_EXIT_IOSIZE);
    }
}

#[cfg(test)]
mod dma_translation_tests {
    use super::{validate_boot_inputs, Arch, DmaTranslation, InterruptControllers, Spec};
    use std::io;

    #[test]
    fn interrupt_controllers_another_board_builds_are_refused_before_qemu_starts() {
        for (arch, interrupts) in [
            (Arch::Riscv64, InterruptControllers::Gicv3),
            (Arch::Aarch64, InterruptControllers::Aia),
            (Arch::X86_64, InterruptControllers::Gicv3),
        ] {
            let mut spec = Spec::for_x86_64_kernel("/definitely/not/a/kernel.elf");
            spec.arch = arch;
            let refused = validate_boot_inputs(&spec.with_interrupts(interrupts))
                .expect_err("no such controller on this board");
            assert_eq!(refused.kind(), io::ErrorKind::Unsupported, "{arch:?}");
        }
    }

    /// A run that asked for a translation unit is refused on every board but
    /// the one that attaches it, before anything is checked or started.
    #[test]
    fn a_board_with_no_such_unit_refuses_a_translated_run() {
        let boards = || {
            [
                Spec::for_x86_64_kernel("/nonexistent/kernel"),
                Spec::for_aarch64_kernel("/nonexistent/kernel"),
                Spec::for_riscv64_kernel("/nonexistent/kernel"),
            ]
        };
        for unit in [
            DmaTranslation::Vtd,
            DmaTranslation::AmdVi,
            DmaTranslation::Smmuv3Stage1,
            DmaTranslation::Smmuv3Stage2,
            DmaTranslation::RiscvStage1,
            DmaTranslation::RiscvStage2,
        ] {
            for spec in boards() {
                let attaches = unit.arch() == Some(spec.arch);
                let outcome = validate_boot_inputs(&spec.with_dma_translation(unit))
                    .expect_err("refused, or no kernel");
                let expected = if attaches {
                    std::io::ErrorKind::NotFound
                } else {
                    std::io::ErrorKind::Unsupported
                };
                assert_eq!(outcome.kind(), expected, "{unit:?}");
            }
        }
    }

    /// The input bridge hangs from the translated `q35` board's PCIe root.
    #[test]
    fn an_input_bridge_needs_the_translated_x86_64_board() {
        for spec in [
            Spec::for_x86_64_kernel("/nonexistent/kernel"),
            Spec::for_aarch64_kernel("/nonexistent/kernel"),
        ] {
            let refused = validate_boot_inputs(&spec.with_input_bridge()).expect_err("refused");
            assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
        }
        let x86 = validate_boot_inputs(
            &Spec::for_x86_64_kernel("/nonexistent/kernel")
                .with_dma_translation(DmaTranslation::AmdVi)
                .with_input_bridge(),
        )
        .expect_err("no kernel");
        assert_eq!(x86.kind(), std::io::ErrorKind::NotFound);
    }

    /// A PCI host bypasses a unit only on the translated x86_64 `q35`
    /// board: elsewhere, or with no unit, the run is refused rather than
    /// booted claiming a topology it lacks.
    #[test]
    fn a_pci_host_bypasses_a_unit_only_on_the_translated_x86_64_board() {
        for spec in [
            Spec::for_x86_64_kernel("/nonexistent/kernel"),
            Spec::for_aarch64_kernel("/nonexistent/kernel")
                .with_dma_translation(DmaTranslation::VirtioIommu),
        ] {
            let refused =
                validate_boot_inputs(&spec.with_pci_bypassing_unit()).expect_err("refused");
            assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
        }
        let x86 = validate_boot_inputs(
            &Spec::for_x86_64_kernel("/nonexistent/kernel")
                .with_dma_translation(DmaTranslation::VirtioIommu)
                .with_pci_bypassing_unit(),
        )
        .expect_err("no kernel");
        assert_eq!(x86.kind(), std::io::ErrorKind::NotFound);
    }

    /// The virtio-iommu sits in the slot the first message source would, so
    /// the two are refused together rather than left for QEMU to reject.
    #[test]
    fn message_sources_beside_a_virtio_iommu_are_refused() {
        let spec = || {
            Spec::for_aarch64_kernel("/nonexistent/kernel")
                .with_dma_translation(DmaTranslation::VirtioIommu)
        };
        let refused = validate_boot_inputs(&spec().with_message_sources(1)).expect_err("refused");
        assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
        let alone = validate_boot_inputs(&spec()).expect_err("no kernel");
        assert_eq!(alone.kind(), std::io::ErrorKind::NotFound);
    }

    /// QEMU's default granule is the host's page, so a run pins the kernel's.
    #[test]
    fn a_virtio_iommu_maps_four_kib_pages_whatever_the_host() {
        let device = DmaTranslation::VirtioIommu
            .unit_device()
            .expect("a run creates the virtio-iommu");
        assert!(
            device.split(',').any(|property| property == "granule=4k"),
            "{device}"
        );
    }

    /// A shared input line needs an FDT board's generic host bridge.
    #[test]
    fn a_shared_input_line_needs_an_fdt_board() {
        let x86 = Spec::for_x86_64_kernel("/nonexistent/kernel").with_shared_line_input();
        let refused = validate_boot_inputs(&x86).expect_err("refused");
        assert_eq!(refused.kind(), std::io::ErrorKind::Unsupported);
        for spec in [
            Spec::for_aarch64_kernel("/nonexistent/kernel"),
            Spec::for_riscv64_kernel("/nonexistent/kernel"),
        ] {
            let checked = validate_boot_inputs(&spec.with_shared_line_input());
            assert_eq!(
                checked.expect_err("no kernel").kind(),
                std::io::ErrorKind::NotFound
            );
        }
    }
}
