//! The autoload desktop vertical's **interaction contract**: the shared
//! readiness markers each stage of the scripted click-through waits on,
//! which the freestanding test kernel's PASS gate (`src/kernel.rs`) and the
//! host-side runner's screendump keys and step gates (`tools/xtask`
//! `qemu_tests`) both import, so the script and its observers can never
//! drift (`plans/APPWIN.md` AW3 + AW4).
//!
//! **Every stage gates on a witness only its own subject can produce** — a
//! guest-emitted readiness marker, a named bundle load, or a window's own
//! frame map — never on a cumulative count of an event the whole system
//! emits, and never on traffic to a rendezvous many clients share. Both
//! rules are paid for: the FONT-SERVICE cadence change shifted the old
//! cumulative `MessageDelivered` thresholds so they fired during the
//! terminal stage and stalled the run (`plans/OPEN-DEFECTS.md` D20), and
//! the desktop-info query the Switchboard issues at start-up later fired an
//! "the files window was created" gate that had been keyed on *any* reply
//! over the shared `WINDOW_ENDPOINT`, clicking empty desktop half a second
//! before that window existed. A gate that another component can satisfy is
//! the defect; a stage waits for its own subject or it does not wait at all.
//!
//! The file-manager stages (FM9/FM10/FM11) are deliberately not driven here
//! — they are host-tested in `lib/browse`; this vertical proves driver
//! autoload, unlock, display bind, and the keyboard → session → terminal →
//! pty → shell round trip.
//!
//! The desktop session's window engine is the only port sender in this
//! image, so each `MessageDelivered` is exactly one delivered
//! `WindowEvent`, and the record's `port` field names the window it went
//! to — which is what makes a per-window delivery ordinal attributable
//! where a system-wide total is not:
//!
//! 1. Clicking the files slot relays its default action to the app (the first
//!    delivery to its port), which opens a window at the user's home.
//! 2. That window's first present maps and focuses it, and the session
//!    reports the move app-ward at once: `Focus { focused: true }`.
//! 3. The scripted pointer, which waits on the session's own witness that the
//!    window's first frame is on screen, then reaches the window: the first
//!    delivery after it is shown, on which the guest emits
//!    [`FILES_WINDOW_ACTIVATED_MARKER`] — the served window demonstrably
//!    exists, holds the keyboard and is on the composited desktop, keying the
//!    second screendump.
//! 4. The next delivery to the same port is the click's own, on which the
//!    guest emits [`FILES_HANDSHAKE_MARKER`]: the wake boundary the terminal
//!    stage waits on (the runner holds its library-popup clicks behind it,
//!    and behind the pending dump).
//! 5. The terminal stage (`plans/APPWIN.md` AW4): the taskbar's Library
//!    button opens the program-library popup (a session-owned surface —
//!    no app-ward delivery), its `Terminal` entry spawns the terminal
//!    bundle through the catalog the session merged from the planted
//!    machine store (`plans/NEW-TASKBAR.md` T5), and the terminal's first
//!    present moves the keyboard to it: the files window is told
//!    `Focus { focused: false }` and the terminal `Focus { focused: true }`,
//!    the gate after which the runner types the shell command.
//! 6. Once the terminal is focused, the runner types [`TERMINAL_COMMAND`]
//!    (`sleep 3600` + Enter); the terminal writes the line to the shell,
//!    which resolves and loads the store bundle
//!    [`TERMINAL_ROUND_TRIP_BUNDLE`] (`sleep.app`). That load — attributed
//!    by the bundle's own name — is the AW4 round-trip witness; on it the
//!    guest emits [`CTRL_C_ARM_MARKER`].
//! 7. The pty job-control (`Ctrl-C`) witness (`plans/PTY.md`): the
//!    [`CTRL_C_ARM_MARKER`] gates the runner's [`TERMINAL_CTRL_C_RECOVERY`]
//!    step — a `Ctrl-C` (which the terminal encodes as the `0x03` interrupt
//!    byte) whose cooked-mode line discipline signals the foreground `sleep`
//!    dead, then `true` + Enter. Because the shell is parked in `wait` on
//!    `sleep` until it dies, loading [`CTRL_C_RECOVERY_BUNDLE`] (`true.app`)
//!    is reachable **only** if `Ctrl-C` interrupted `sleep`: keyboard →
//!    session → terminal → pty cooked `^C` → foreground signal → job death →
//!    shell recovery, every hop kernel-attested — the vertical's sixth and
//!    final witness. A failed interrupt leaves `sleep` blocking past the run
//!    budget, so the witness never latches and the run times out (fail
//!    loud).

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The label the file manager's icon-bar slot carries: the name its own
/// signed `AppInfo` states, which is what the session resolves the slot's
/// identity from.
///
/// The host-side script reconstructs the bar with this slot to compute where
/// to click, so naming it once here is what stops the script and the guest
/// from drifting.
pub const FILES_BAR_APP_NAME: &str = "files";

/// Bare name of the application this vertical's script launches from the
/// program library — the bundle is `<system application store>/<name>.app`,
/// composed from the shared `lib/abi` spellings rather than written out.
///
/// Named here for the same reason as the slot above: the host script resolves
/// the popup row to click from it, so one definition keeps the row it clicks
/// and the bundle the guest witnesses name in step.
pub const TERMINAL_BAR_APP_NAME: &str = "terminal";

/// Guest marker: the files window, focused and on screen, received the first
/// delivery after the session showed it — it exists, is active, and the
/// compositor has the frame the second screendump reads.
///
/// Counted **on that window's own port**, not system-wide, so no other
/// app's, service's or session surface's traffic can advance it; test-only.
pub const FILES_WINDOW_ACTIVATED_MARKER: &str = "AUTOLOAD files window activated";

/// Deliveries to the files window's own port that
/// [`FILES_WINDOW_ACTIVATED_MARKER`] reports: the slot's relayed action, the
/// focus report its window's first present brings, then the scripted
/// pointer's first delivery once the window is on screen.
pub const FILES_ACTIVATION_DELIVERIES: u32 = 3;

/// Guest marker: a further delivery from the scripted clicks reached the
/// still-focused files window. The terminal stage's library-popup clicks gate
/// on it, so they fire in a wake strictly after the verified second dump's
/// frame.
pub const FILES_HANDSHAKE_MARKER: &str = "AUTOLOAD files handshake delivered";

/// Deliveries to the files window's own port that [`FILES_HANDSHAKE_MARKER`]
/// reports: the activation's three, then the next.
pub const FILES_HANDSHAKE_DELIVERIES: u32 = 4;

/// Guest marker: the terminal window first becomes the focused key
/// recipient (first app-ward delivery to the second distinct window port;
/// files is first, terminal second). [`TERMINAL_COMMAND`] typing gates on
/// this, not a delivery count, since only a delivery to the terminal's own
/// port proves focus routed to it. Mirrors the [`CTRL_C_ARM_MARKER`]
/// readiness handshake; test-only.
pub const TERMINAL_FOCUSED_MARKER: &str = "AUTOLOAD terminal focused";

/// The command the runner types into the focused terminal: a real store
/// bundle the shell resolves and spawns as a **blocking foreground job**.
/// `sleep 3600` parks off-CPU far past the run budget, so its spawn is the
/// round-trip witness *and* it stays alive as the foreground job the
/// [`TERMINAL_CTRL_C_RECOVERY`] step then interrupts — proving the pty
/// cooked-mode `Ctrl-C` line discipline end to end (`plans/PTY.md`).
pub const TERMINAL_COMMAND: &str = "sleep 3600\n";

/// The on-disk bundle path the shell loads for [`TERMINAL_COMMAND`]. The
/// guest attributes the AW4 round-trip witness to *this exact bundle load*
/// (the `bundle` field of the load gate's load record), not to a fragile
/// cumulative delivery count: `sleep` is loaded only by the shell running
/// the typed command, so the witness is uniquely and unambiguously that
/// event. Its load is also the readiness point at which the guest emits
/// [`CTRL_C_ARM_MARKER`].
pub const TERMINAL_ROUND_TRIP_BUNDLE: &str = "/System/Commands/sleep.app";

/// The on-disk bundle path the shell loads for the recovered `true` of
/// [`TERMINAL_CTRL_C_RECOVERY`]. The guest attributes the pty `Ctrl-C`
/// job-control witness to *this exact bundle load*: the shell is parked in
/// `wait` on `sleep` and can load and run `true` only once `Ctrl-C`
/// interrupted `sleep`, so `true`'s load is the end-to-end job-control
/// witness (the last of the vertical's six PASS witnesses).
pub const CTRL_C_RECOVERY_BUNDLE: &str = "/System/Commands/true.app";

/// The follow-on the runner types once the `sleep` spawn has latched (the
/// [`CTRL_C_ARM_MARKER`] gate): a `Ctrl-C` (the `\u{3}` ETX byte the
/// runner injects as the QEMU `ctrl-c` chord, which the terminal encodes
/// through the shared `lib/keymap` rule as the `0x03` interrupt byte) then
/// `true` + Enter. The `Ctrl-C` drives the pty cooked-mode line discipline
/// to signal the foreground `sleep` dead; the shell, unblocked from its
/// `wait`, then reads and spawns `true` — whose bundle load
/// ([`CTRL_C_RECOVERY_BUNDLE`]) is the guest's job-control witness.
pub const TERMINAL_CTRL_C_RECOVERY: &str = "\u{3}true\n";

/// The serial marker the guest kernel emits once `sleep`'s image has loaded
/// (the [`TERMINAL_COMMAND`] round trip), so the host runner injects
/// [`TERMINAL_CTRL_C_RECOVERY`] in a later wake, once the job exists.
///
/// The shell's spawn hands `sleep` the terminal before `sleep` can run, so
/// the load, and the marker after it, follow the hand-over by construction.
pub const CTRL_C_ARM_MARKER: &str = "PTY ctrl-c armed";
