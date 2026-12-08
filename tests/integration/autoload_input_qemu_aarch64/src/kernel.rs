//! The production aarch64 boot as a display world, passing once every witness
//! of the desktop run is in.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_abi::display_ipc::DISPLAY_ENDPOINT;
use tairix_abi::window_ipc::is_event_endpoint;
use tairix_appload::events::APP_LOADED;
use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
use tairix_itest_desktop_witness::window_shown;
use tairix_itest_port_kernel::SERIAL_SINK;
use tairix_itest_witness::{field_str, marker};
use tairix_kernel_core::AuditEvent;
use tairix_log::{Event, Sink};
use tairix_test_autoload_input_qemu_aarch64::{
    CTRL_C_ARM_MARKER, CTRL_C_RECOVERY_BUNDLE, FILES_ACTIVATION_DELIVERIES,
    FILES_HANDSHAKE_DELIVERIES, FILES_HANDSHAKE_MARKER, FILES_WINDOW_ACTIVATED_MARKER,
    TERMINAL_ROUND_TRIP_BUNDLE,
};
use tairix_util::fmt::format_hex_u64;

/// No window has been delivered to.
const NO_WINDOW: u64 = 0;

/// The desktop run's six witnesses — a key and a pointer event delivered by
/// the autoloaded input drivers, the users database loaded off the root the
/// typed passphrase unlocked, the display service bound to its reserved
/// endpoint, the typed command's `sleep` loaded, and `true` loaded after it,
/// which the shell reaches only once a `Ctrl-C` ended `sleep` — and the
/// readiness markers the runner's script waits on, each said as its own
/// subject produces it.
struct Desktop {
    /// A key was delivered.
    key: AtomicBool,
    /// A pointer event was delivered.
    pointer: AtomicBool,
    /// The users database was loaded.
    users: AtomicBool,
    /// The display service bound its reserved endpoint.
    display: AtomicBool,
    /// The first window an event was delivered to, the files window.
    files: AtomicU64,
    /// The desktop said the files window's first frame is on screen: it is
    /// the first window the desktop shows.
    files_shown: AtomicBool,
    /// Deliveries to the files window since it was shown, counted on its own
    /// port so no other surface can advance its markers.
    files_deliveries: AtomicU32,
    /// The typed command's `sleep` was loaded.
    sleep: AtomicBool,
    /// `true` was loaded after it.
    recovered: AtomicBool,
}

impl Desktop {
    /// Nothing in yet.
    const fn new() -> Self {
        Self {
            key: AtomicBool::new(false),
            pointer: AtomicBool::new(false),
            users: AtomicBool::new(false),
            display: AtomicBool::new(false),
            files: AtomicU64::new(NO_WINDOW),
            files_shown: AtomicBool::new(false),
            files_deliveries: AtomicU32::new(0),
            sleep: AtomicBool::new(false),
            recovered: AtomicBool::new(false),
        }
    }

    /// Note what the audit record `event` witnesses.
    fn note(&self, event: &Event<'_>) {
        if event.id == AuditEvent::InputDelivered.id() {
            match field_str(event, "kind") {
                Some("key") => self.key.store(true, Ordering::Release),
                Some("pointer") => self.pointer.store(true, Ordering::Release),
                _ => {}
            }
        } else if event.id == AuditEvent::UsersDbLoaded.id() {
            self.users.store(true, Ordering::Release);
        } else if event.id == tairix_kernel_ipc::AuditEvent::CallEndpointCreated.id() {
            let mut hex = [0u8; 16];
            // Only the display service may bind a reserved endpoint.
            if field_str(event, "endpoint") == Some(format_hex_u64(DISPLAY_ENDPOINT, &mut hex)) {
                self.display.store(true, Ordering::Release);
            }
        } else if event.id == tairix_kernel_ipc::AuditEvent::MessageDelivered.id() {
            self.window_delivery(event);
        } else if event.id == APP_LOADED {
            self.bundle_loaded(event);
        }
    }

    /// The scripted click-through's progress, from the window a window event
    /// went to: the files window's, the first delivered to.
    fn window_delivery(&self, event: &Event<'_>) {
        // Other mailboxes, the Switchboard's among them, would take the files
        // window's place.
        let Some(port) = field_str(event, "port")
            .and_then(|port| u64::from_str_radix(port, 16).ok())
            .filter(|&port| is_event_endpoint(port))
        else {
            return;
        };
        let files = self
            .files
            .compare_exchange(NO_WINDOW, port, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|first| first, |_| port);
        if files == port && self.files_shown.load(Ordering::Acquire) {
            self.files_delivery();
        }
    }

    /// One delivery to the files window since it was shown, saying the marker
    /// its ordinal completes. What reaches it before — its stacking and focus
    /// reports among them — is the session's to send as it sees fit.
    fn files_delivery(&self) {
        let delivered = self
            .files_deliveries
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        if delivered == FILES_ACTIVATION_DELIVERIES {
            say(FILES_WINDOW_ACTIVATED_MARKER);
        } else if delivered == FILES_HANDSHAKE_DELIVERIES {
            say(FILES_HANDSHAKE_MARKER);
        }
    }

    /// The shell's loads, each attributed by its bundle: `sleep` only by the
    /// typed command, `true` only by the recovery after it.
    fn bundle_loaded(&self, event: &Event<'_>) {
        let bundle = field_str(event, "bundle");
        if bundle == Some(TERMINAL_ROUND_TRIP_BUNDLE) {
            if !self.sleep.swap(true, Ordering::AcqRel) {
                say(CTRL_C_ARM_MARKER);
            }
        } else if bundle == Some(CTRL_C_RECOVERY_BUNDLE) && self.sleep.load(Ordering::Acquire) {
            self.recovered.store(true, Ordering::Release);
        }
    }

    /// Whether every witness is in.
    fn complete(&self) -> bool {
        [
            &self.key,
            &self.pointer,
            &self.users,
            &self.display,
            &self.sleep,
            &self.recovered,
        ]
        .iter()
        .all(|witness| witness.load(Ordering::Acquire))
    }
}

impl Witness for Desktop {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        match stream {
            Stream::Audit => self.note(event),
            Stream::Log => {
                if window_shown(event).is_some() {
                    self.files_shown.store(true, Ordering::Release);
                }
            }
        }
        if self.complete() {
            Verdict::Pass("every witness of the desktop run is in")
        } else {
            Verdict::Pending
        }
    }
}

/// Say `message` on serial: a readiness marker the runner's script waits on.
fn say(message: &'static str) {
    SERIAL_SINK.write_event(&marker(message));
}

// Debug: the runner types once the drivers' audited `irq_bind`, a Debug
// record, is on serial.
tairix_itest_boot_chassis::observed_kernel!(Desktop, Level::Debug);
