//! What the freestanding QEMU integration kernels' PASS witnesses read: an
//! audit record, and the fixtures the runner plants for them.
//!
//! A guest kernel's sink compiles only for its bare-metal target, where no
//! host test reaches it, so a reading every vertical shares lives here and is
//! proven once, as does a fixture the runner writes and a guest checks.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::Errno;
use tairix_log::{Event, EventId, FieldValue, Level};
use tairix_util::fmt::{format_hex_u64, format_i32};

/// The value `event` carries under `key`: the first field so named.
#[must_use]
pub fn field<'e>(event: &'e Event<'_>, key: &str) -> Option<&'e FieldValue<'e>> {
    event
        .fields
        .iter()
        .find(|field| field.key == key)
        .map(|field| &field.value)
}

/// The unsigned integer `event` carries under `key`: the first such field
/// holding one, or `None`.
#[must_use]
pub fn field_u64(event: &Event<'_>, key: &str) -> Option<u64> {
    event.fields.iter().find_map(|field| match field.value {
        FieldValue::UnsignedInt(value) if field.key == key => Some(value),
        _ => None,
    })
}

/// The signed integer `event` carries under `key`: the first such field
/// holding one, or `None`.
#[must_use]
pub fn field_i64(event: &Event<'_>, key: &str) -> Option<i64> {
    event.fields.iter().find_map(|field| match field.value {
        FieldValue::SignedInt(value) if field.key == key => Some(value),
        _ => None,
    })
}

/// Byte `i` of the sector the runner plants at the start of a scratch disk.
#[must_use]
pub const fn sector0_byte(i: usize) -> u8 {
    i.to_le_bytes()[0]
}

/// The PCI slot the runner plants the first `edu` message source in, the next
/// ones in the slots after it.
pub const MESSAGE_SOURCE_SLOT: u8 = 2;

/// The note a virtio-input vertical prints once its device's event queue has
/// buffers posted, the cue the runner injects input on: QEMU holds an event
/// until the first buffer is there.
pub const VIRTIO_INPUT_READY: &str = "virtio-qemu: virtio-input eventq armed";

/// The text `event` carries under `key`: the first such field holding a
/// string, or `None`.
#[must_use]
pub fn field_str<'e>(event: &Event<'e>, key: &str) -> Option<&'e str> {
    event.fields.iter().find_map(|field| match field.value {
        FieldValue::Str(value) if field.key == key => Some(value),
        _ => None,
    })
}

/// Whether `bundle` — an `APP_LOADED` record's `bundle` field — is the bundle
/// `<store>/<name>.app`, spelled with the shared `lib/abi` suffix rather than
/// a path written out.
#[must_use]
pub fn names_bundle(bundle: &str, store: &str, name: &str) -> bool {
    bundle
        .strip_prefix(store)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|leaf| leaf.strip_suffix(tairix_abi::BUNDLE_SUFFIX))
        .is_some_and(|leaf| leaf == name)
}

/// The command word the login shell runs as.
pub const LOGIN_SHELL: &str = "elsh";

/// The kernel's audited record of a dispatched syscall, which a vertical
/// reads a program's calls and its exit off.
pub const SYSCALL_INVOKED: EventId = tairix_kernel_syscall::AuditEvent::SyscallInvoked.id();

/// Whether `event` is the kernel's audit of `call` rejected with `errno`,
/// which the dispatcher names in decimal under `err`.
#[must_use]
pub fn rejected(event: &Event<'_>, call: &str, errno: Errno) -> bool {
    let mut digits = [0u8; 12];
    event.id == tairix_kernel_syscall::AuditEvent::SyscallHandlerRejected.id()
        && field_str(event, "sc") == Some(call)
        && field_str(event, "err") == Some(format_i32(errno.as_i32(), &mut digits))
}

/// A scripted vertical's end: the login shell's audited exit after a fixture's.
///
/// The record names no exit status, so a failing fixture's exit arms it too;
/// what keeps a failure from passing is the script, which types the shell's
/// `exit` only once the fixture has printed its pass, so a fixture that fails
/// leaves the run to time out with its reason on serial. No other process's
/// exit ends the run, and ending it on the fixture's own would leave the
/// script's last line owed.
pub struct FixtureExit {
    fixtures: &'static [&'static str],
    exited: AtomicBool,
}

impl FixtureExit {
    /// Neither exit in, for a run whose fixture runs as any of `fixtures`,
    /// read off [`SYSCALL_INVOKED`].
    #[must_use]
    pub const fn new(fixtures: &'static [&'static str]) -> Self {
        Self {
            fixtures,
            exited: AtomicBool::new(false),
        }
    }

    /// Read `event`, answering whether it is the shell's exit after a
    /// fixture's.
    pub fn passed(&self, event: &Event<'_>) -> bool {
        if event.id != SYSCALL_INVOKED || field_str(event, "sc") != Some("exit") {
            return false;
        }
        match field_str(event, "comm") {
            Some(comm) if self.fixtures.contains(&comm) => {
                self.exited.store(true, Ordering::Release);
                false
            }
            Some(LOGIN_SHELL) => self.exited.load(Ordering::Acquire),
            _ => false,
        }
    }
}

/// What a guest sink prints on serial as a progress marker: an event carrying
/// `message` alone, which is the whole fact.
#[must_use]
pub const fn marker(message: &'static str) -> Event<'static> {
    Event {
        level: Level::Info,
        id: EventId(0),
        message,
        fields: &[],
    }
}

/// One step of a [`SyscallChain`]: the process the kernel attests and the
/// syscall it dispatched, as a dispatched-syscall record's `comm` and `sc`
/// fields render them.
pub type ChainStep = (&'static str, &'static str);

/// What one record did to a [`SyscallChain`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ChainNote {
    /// It is not the record the chain is owed, and changed nothing.
    Unrelated,
    /// It latched a step.
    Latched {
        /// The rounds the chain had completed before it.
        round: u32,
        /// The step's index in the chain.
        step: usize,
    },
    /// It was the owed instance step made by a task other than the instance
    /// the chain watches, so the round starts again.
    Foreign,
}

/// Dispatched syscalls that must land in a fixed order, round after round, one
/// step of every round made by one kernel-attested task.
///
/// A record that is not the one owed is ignored, because unrelated calls
/// separate the steps of a real chain: what is asserted is their relative
/// order. The task first making the instance step is captured, and only it
/// completes a round after, so the rounds are one instance's rather than any
/// process's of that name.
pub struct SyscallChain {
    chain: &'static [ChainStep],
    instance_step: usize,
    /// The rounds completed in the high half and the step owed in the low, in
    /// one word, so a record moves both or neither.
    position: AtomicU64,
    /// The instance's task, or [`NO_TASK`] before the instance step latched.
    instance: AtomicU64,
}

/// No task has made the instance step. Task 0 is the in-kernel system context,
/// which makes no user-space syscall, so no record names it.
const NO_TASK: u64 = 0;

/// Bits of a [`SyscallChain`] position below its rounds: the step owed.
const STEP_BITS: u32 = 32;

/// The position `round` rounds in, with step `step` owed.
fn pack(round: u32, step: u32) -> u64 {
    (u64::from(round) << STEP_BITS) | u64::from(step)
}

/// The rounds completed and the step owed at `position`.
fn unpack(position: u64) -> (u32, u32) {
    let round = u32::try_from(position >> STEP_BITS).unwrap_or(u32::MAX);
    let step = u32::try_from(position & u64::from(u32::MAX)).unwrap_or(u32::MAX);
    (round, step)
}

impl SyscallChain {
    /// A chain owed its first step, its step `instance_step` made by one task
    /// every round.
    #[must_use]
    pub const fn new(chain: &'static [ChainStep], instance_step: usize) -> Self {
        Self {
            chain,
            instance_step,
            position: AtomicU64::new(0),
            instance: AtomicU64::new(NO_TASK),
        }
    }

    /// Read the dispatched-syscall record `event`, answering what it did.
    ///
    /// The process, the syscall and the task are the record's own
    /// kernel-attested fields, so no principal can present itself as another.
    /// A record making the instance step whose task cannot be read is refused
    /// rather than taken as a match.
    pub fn note(&self, event: &Event<'_>) -> ChainNote {
        let at = self.position.load(Ordering::Acquire);
        let (round, step) = unpack(at);
        let index = usize::try_from(step).unwrap_or(usize::MAX);
        let Some(&(comm, call)) = self.chain.get(index) else {
            return ChainNote::Unrelated;
        };
        if field_str(event, "comm") != Some(comm) || field_str(event, "sc") != Some(call) {
            return ChainNote::Unrelated;
        }
        if index == self.instance_step && !self.is_instance(field_str(event, "task")) {
            // A record that moved the chain meanwhile stands.
            let _ = self.position.compare_exchange(
                at,
                pack(round, 0),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return ChainNote::Foreign;
        }
        let next = if index + 1 < self.chain.len() {
            pack(round, step + 1)
        } else {
            pack(round.saturating_add(1), 0)
        };
        match self
            .position
            .compare_exchange(at, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => ChainNote::Latched { round, step: index },
            // Another record latched the step first.
            Err(_) => ChainNote::Unrelated,
        }
    }

    /// The rounds the chain has completed.
    #[must_use]
    pub fn rounds(&self) -> u32 {
        unpack(self.position.load(Ordering::Acquire)).0
    }

    /// Whether `task`, the hex task field of a record making the instance step,
    /// names the instance: captured if none is yet.
    fn is_instance(&self, task: Option<&str>) -> bool {
        let Some(task) = task.and_then(|task| u64::from_str_radix(task, 16).ok()) else {
            return false;
        };
        if task == NO_TASK {
            return false;
        }
        match self
            .instance
            .compare_exchange(NO_TASK, task, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => true,
            Err(captured) => captured == task,
        }
    }
}

/// The login screen's witnesses that its frame reached a display: the system
/// service store's greeter bundle was verified and loaded, the greeter took the
/// screen, and then the process the kernel names as serving the display endpoint
/// reported the first client frame its display took — a report the service makes
/// only once a present was accepted, and the kernel attributes to its emitter.
/// Only whoever has the screen can present, so the frame is the greeter's.
pub struct GreeterFrame {
    loaded: AtomicBool,
    loaded_again: AtomicBool,
    has_screen: AtomicBool,
    /// The process serving the display endpoint, [`NO_SERVER`] until the
    /// kernel names one.
    display: AtomicU64,
    presented: AtomicBool,
}

/// The word the greeter runs as.
const GREETER: &str = "greeter";

/// No process is known to serve the display endpoint.
const NO_SERVER: u64 = u64::MAX;

/// Which of the boot's two streams a record arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// The audit stream, which only the kernel writes.
    Audit,
    /// The diagnostic stream, which a process may write to as well, naming any
    /// record id.
    Log,
}

/// The records a [`GreeterFrame`] reads.
#[derive(Copy, Clone, Debug)]
pub struct GreeterRecords {
    /// The bundle loader's record of a verified, loaded bundle.
    pub app_loaded: EventId,
    /// The IPC layer's record of a call endpoint bound, naming its process.
    pub endpoint_created: EventId,
    /// The display service's record of the first frame its display took.
    pub first_present: EventId,
}

impl GreeterFrame {
    /// No witness in.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            loaded: AtomicBool::new(false),
            loaded_again: AtomicBool::new(false),
            has_screen: AtomicBool::new(false),
            display: AtomicU64::new(NO_SERVER),
            presented: AtomicBool::new(false),
        }
    }

    /// Whether the greeter was loaded more than once: `login` has it read ahead
    /// of its start, so a second load is the first one's work thrown away.
    pub fn loaded_again(&self) -> bool {
        self.loaded_again.load(Ordering::Acquire)
    }

    /// Read `event`, off `stream`, answering whether every witness is in. All but
    /// the frame, which is the display service's own record, count only off the
    /// audit stream, which no process can write.
    pub fn observe(&self, event: &Event<'_>, stream: Stream, records: GreeterRecords) -> bool {
        let audited = stream == Stream::Audit;
        if audited && event.id == records.app_loaded {
            let greeter = tairix_abi::GREETER_RUN_PATH
                .rsplit_once('/')
                .map(|(bundle, _)| bundle);
            if greeter.is_some()
                && field_str(event, "bundle") == greeter
                && self.loaded.swap(true, Ordering::AcqRel)
            {
                self.loaded_again.store(true, Ordering::Release);
            }
        } else if audited && event.id == SYSCALL_INVOKED {
            if field_str(event, "comm") == Some(GREETER)
                && field_str(event, "sc") == Some("display_acquire")
            {
                self.has_screen.store(true, Ordering::Release);
            }
        } else if audited && event.id == records.endpoint_created {
            let mut hex = [0u8; 16];
            let endpoint = format_hex_u64(tairix_abi::display_ipc::DISPLAY_ENDPOINT, &mut hex);
            if let (Some(bound), Some(process)) =
                (field_str(event, "endpoint"), field_u64(event, "process"))
            {
                if bound == endpoint {
                    self.display.store(process, Ordering::Release);
                }
            }
        } else if !audited
            && event.id == records.first_present
            && self.has_screen.load(Ordering::Acquire)
        {
            let server = self.display.load(Ordering::Acquire);
            // The kernel stamps a process's record with its emitter first.
            if server != NO_SERVER && field_u64(event, "task") == Some(server) {
                self.presented.store(true, Ordering::Release);
            }
        }
        self.loaded.load(Ordering::Acquire) && self.presented.load(Ordering::Acquire)
    }
}

impl Default for GreeterFrame {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;

    use super::{
        field, field_i64, field_str, field_u64, marker, names_bundle, rejected, sector0_byte,
        ChainNote, ChainStep, FixtureExit, GreeterFrame, GreeterRecords, Stream, SyscallChain,
        LOGIN_SHELL, SYSCALL_INVOKED,
    };
    use tairix_abi::{Errno, SYSTEM_APPLICATION_STORE, SYSTEM_SERVICE_STORE};
    use tairix_log::{Event, EventId, Field, FieldValue, Level};

    /// The audited exit of the process running as `comm`.
    fn exit_of(comm: &'static str, run: impl FnOnce(&Event<'_>)) {
        exit_recorded_as(SYSCALL_INVOKED, comm, run);
    }

    /// `comm`'s exit, as a record of `id`.
    fn exit_recorded_as(id: EventId, comm: &'static str, run: impl FnOnce(&Event<'_>)) {
        let fields = [
            Field {
                key: "sc",
                value: FieldValue::Str("exit"),
            },
            Field {
                key: "comm",
                value: FieldValue::Str(comm),
            },
        ];
        run(&Event {
            level: Level::Debug,
            id,
            message: "",
            fields: &fields,
        });
    }

    #[test]
    fn a_rejection_is_read_off_the_dispatcher_s_record_of_that_call_and_errno_alone() {
        let mut digits = [0u8; 12];
        let denied = tairix_util::fmt::format_i32(Errno::PermissionDenied.as_i32(), &mut digits);
        let fields = [
            Field {
                key: "sc",
                value: FieldValue::Str("rlimit_set"),
            },
            Field {
                key: "err",
                value: FieldValue::Str(denied),
            },
        ];
        let record = |id| Event {
            level: Level::Error,
            id,
            message: "",
            fields: &fields,
        };
        let rejection = tairix_kernel_syscall::AuditEvent::SyscallHandlerRejected.id();
        assert!(rejected(
            &record(rejection),
            "rlimit_set",
            Errno::PermissionDenied
        ));
        assert!(!rejected(
            &record(rejection),
            "rlimit_set",
            Errno::NotSupported
        ));
        assert!(!rejected(
            &record(rejection),
            "resource_open",
            Errno::PermissionDenied
        ));
        assert!(!rejected(
            &record(SYSCALL_INVOKED),
            "rlimit_set",
            Errno::PermissionDenied
        ));
    }

    #[test]
    fn a_vertical_ends_on_the_shell_s_exit_after_its_fixture_s_and_on_nothing_else() {
        let end = FixtureExit::new(&["images"]);
        exit_of(LOGIN_SHELL, |event| {
            assert!(!end.passed(event), "the shell before the fixture");
        });
        exit_of("mount", |event| assert!(!end.passed(event)));
        exit_of("images", |event| {
            assert!(!end.passed(event), "the fixture's own exit");
        });
        exit_of("unmount", |event| {
            assert!(!end.passed(event), "another program's exit");
        });
        exit_of(LOGIN_SHELL, |event| assert!(end.passed(event)));
        let other = FixtureExit::new(&["images"]);
        let another = EventId(SYSCALL_INVOKED.0 + 1);
        exit_recorded_as(another, "images", |event| assert!(!other.passed(event)));
        exit_recorded_as(another, LOGIN_SHELL, |event| {
            assert!(!other.passed(event), "another record names no exit");
        });
    }

    #[test]
    fn any_of_a_run_s_fixtures_arms_it_and_each_of_their_exits_counts_as_one() {
        let end = FixtureExit::new(&["audiotone", "play"]);
        exit_of("play", |event| assert!(!end.passed(event)));
        exit_of("play", |event| {
            assert!(
                !end.passed(event),
                "the player's decoder worker is the player"
            );
        });
        exit_of("soundd", |event| {
            assert!(!end.passed(event), "a service's exit is not the shell's");
        });
        exit_of(LOGIN_SHELL, |event| assert!(end.passed(event)));
        let tone = FixtureExit::new(&["audiotone", "play"]);
        exit_of("audiotone", |event| assert!(!tone.passed(event)));
        exit_of(LOGIN_SHELL, |event| assert!(tone.passed(event)));
    }

    #[test]
    fn a_value_reads_as_the_first_field_under_its_key() {
        let fields = [
            Field {
                key: "stopped",
                value: FieldValue::UnsignedInt(2),
            },
            Field {
                key: "stopped",
                value: FieldValue::Str("later"),
            },
        ];
        let event = Event {
            level: Level::Info,
            id: EventId(1),
            message: "",
            fields: &fields,
        };
        assert_eq!(field(&event, "stopped"), Some(&FieldValue::UnsignedInt(2)));
        assert_eq!(field(&event, "absent"), None);
    }

    #[test]
    fn a_field_reads_as_the_first_text_under_its_key() {
        let fields = [
            Field {
                key: "kind",
                value: FieldValue::UnsignedInt(3),
            },
            Field {
                key: "kind",
                value: FieldValue::Str("touch"),
            },
            Field {
                key: "kind",
                value: FieldValue::Str("key"),
            },
        ];
        let event = Event {
            level: Level::Info,
            id: EventId(1),
            message: "",
            fields: &fields,
        };
        assert_eq!(field_str(&event, "kind"), Some("touch"));
        assert_eq!(field_str(&event, "bundle"), None);
    }

    #[test]
    fn a_signed_value_reads_as_the_first_signed_integer_under_its_key() {
        let fields = [
            Field {
                key: "wall_secs",
                value: FieldValue::UnsignedInt(7),
            },
            Field {
                key: "wall_secs",
                value: FieldValue::SignedInt(-3),
            },
            Field {
                key: "wall_secs",
                value: FieldValue::SignedInt(9),
            },
        ];
        let event = Event {
            level: Level::Info,
            id: EventId(1),
            message: "",
            fields: &fields,
        };
        assert_eq!(field_i64(&event, "wall_secs"), Some(-3));
        assert_eq!(field_i64(&event, "absent"), None);
    }

    #[test]
    fn a_field_reads_as_the_first_unsigned_integer_under_its_key() {
        let fields = [
            Field {
                key: "iova",
                value: FieldValue::Str("high"),
            },
            Field {
                key: "iova",
                value: FieldValue::UnsignedInt(0x1000),
            },
            Field {
                key: "iova",
                value: FieldValue::UnsignedInt(0x2000),
            },
        ];
        let event = Event {
            level: Level::Info,
            id: EventId(1),
            message: "",
            fields: &fields,
        };
        assert_eq!(field_u64(&event, "iova"), Some(0x1000));
        assert_eq!(field_u64(&event, "stream"), None);
    }

    #[test]
    fn the_planted_sector_counts_each_byte_s_offset_modulo_256() {
        assert_eq!(sector0_byte(0), 0);
        assert_eq!(sector0_byte(255), 255);
        assert_eq!(sector0_byte(256), 0);
        assert_eq!(sector0_byte(511), 255);
    }

    #[test]
    fn a_bundle_is_named_only_by_its_own_store_name_and_suffix() {
        let store = SYSTEM_APPLICATION_STORE;
        let bundle = |path: &str| names_bundle(path, store, "terminal");
        assert!(bundle(&format!("{store}/terminal.app")));
        assert!(!bundle(&format!("{store}/terminals.app")));
        assert!(!bundle(&format!("{store}/terminal")));
        assert!(
            !bundle(&format!("{store}/games/terminal.app")),
            "a nested bundle"
        );
        assert!(!bundle(&format!("{store}x/terminal.app")), "a longer store");
        assert!(!bundle(&format!("{store}terminal.app")), "no separator");
        assert!(!names_bundle(
            &format!("{SYSTEM_SERVICE_STORE}/terminal.app"),
            store,
            "terminal"
        ));
        assert!(!bundle(""));
    }

    /// A login screen's witness, shown the records of one arriving.
    struct Arrival(GreeterFrame);

    impl Arrival {
        const RECORDS: GreeterRecords = GreeterRecords {
            app_loaded: EventId(11_001),
            endpoint_created: EventId(3_040),
            first_present: EventId(15_001),
        };

        const fn new() -> Self {
            Self(GreeterFrame::new())
        }

        fn see(&self, stream: Stream, id: EventId, fields: &[Field<'_>]) -> bool {
            let event = Event {
                level: Level::Info,
                id,
                message: "",
                fields,
            };
            self.0.observe(&event, stream, Self::RECORDS)
        }

        fn loaded(&self, stream: Stream) -> bool {
            let greeter = format!("{SYSTEM_SERVICE_STORE}/greeter.app");
            let bundle = Field {
                key: "bundle",
                value: FieldValue::Str(&greeter),
            };
            self.see(stream, Self::RECORDS.app_loaded, &[bundle])
        }

        fn bound(&self, stream: Stream, endpoint: u64, process: u64) -> bool {
            let endpoint = format!("{endpoint:016x}");
            let fields = [
                Field {
                    key: "endpoint",
                    value: FieldValue::Str(&endpoint),
                },
                Field {
                    key: "process",
                    value: FieldValue::UnsignedInt(process),
                },
            ];
            self.see(stream, Self::RECORDS.endpoint_created, &fields)
        }

        fn taken(&self, stream: Stream, comm: &str) -> bool {
            let fields = [("sc", "display_acquire"), ("comm", comm)].map(|(key, value)| Field {
                key,
                value: FieldValue::Str(value),
            });
            self.see(stream, SYSCALL_INVOKED, &fields)
        }

        fn presented(&self, task: u64) -> bool {
            let emitter = Field {
                key: "task",
                value: FieldValue::UnsignedInt(task),
            };
            self.see(Stream::Log, Self::RECORDS.first_present, &[emitter])
        }
    }

    #[test]
    fn a_greeter_frame_is_the_display_server_s_first_once_the_greeter_has_the_screen() {
        const DISPLAY: u64 = tairix_abi::display_ipc::DISPLAY_ENDPOINT;
        let arrival = Arrival::new();
        assert!(
            !arrival.loaded(Stream::Log)
                && !arrival.bound(Stream::Log, DISPLAY, 39)
                && !arrival.taken(Stream::Log, "greeter")
                && !arrival.presented(39),
            "what a process writes of the first three proves nothing"
        );
        assert!(!arrival.bound(Stream::Audit, DISPLAY, 40));
        assert!(
            !arrival.presented(40),
            "a frame before the greeter is nobody's"
        );
        assert!(!arrival.loaded(Stream::Audit));
        assert!(!arrival.taken(Stream::Audit, "desktop"));
        assert!(
            !arrival.presented(40),
            "one read ahead of its start has shown nothing"
        );
        assert!(!arrival.taken(Stream::Audit, "greeter"));
        assert!(
            !arrival.presented(41),
            "a report from a process not serving the display proves nothing"
        );
        assert!(!arrival.bound(Stream::Audit, 7, 41));
        assert!(!arrival.presented(41));
        assert!(arrival.presented(40));
    }

    #[test]
    fn a_greeter_loaded_a_second_time_is_told_by_the_kernels_word_alone() {
        let arrival = Arrival::new();
        let _ = arrival.loaded(Stream::Audit);
        assert!(!arrival.0.loaded_again());
        let _ = arrival.loaded(Stream::Log);
        assert!(!arrival.0.loaded_again());
        let _ = arrival.loaded(Stream::Audit);
        assert!(arrival.0.loaded_again());
    }

    /// The steps a session-to-viewer delegation is recognised by.
    const DELEGATION: [ChainStep; 2] = [("desktop", "fd_grant"), ("view", "fd_redeem")];

    /// What `chain` makes of the dispatched-syscall record of the process
    /// `comm` making `call` from task `task`.
    fn note(
        chain: &SyscallChain,
        comm: &'static str,
        call: &'static str,
        task: &'static str,
    ) -> ChainNote {
        let fields = [
            Field {
                key: "task",
                value: FieldValue::Str(task),
            },
            Field {
                key: "comm",
                value: FieldValue::Str(comm),
            },
            Field {
                key: "sc",
                value: FieldValue::Str(call),
            },
        ];
        chain.note(&Event {
            level: Level::Debug,
            id: SYSCALL_INVOKED,
            message: "",
            fields: &fields,
        })
    }

    #[test]
    fn a_chain_latches_its_steps_in_order_past_unrelated_records() {
        let chain = SyscallChain::new(&DELEGATION, 1);
        assert_eq!(
            note(&chain, "view", "fd_redeem", "2a"),
            ChainNote::Unrelated,
            "a redeem before any grant"
        );
        assert_eq!(
            note(&chain, "desktop", "fd_grant", "1"),
            ChainNote::Latched { round: 0, step: 0 }
        );
        assert_eq!(
            note(&chain, "files", "fd_redeem", "3"),
            ChainNote::Unrelated,
            "another principal's redeem"
        );
        assert_eq!(
            note(&chain, "desktop", "fd_grant", "1"),
            ChainNote::Unrelated,
            "a latched step is owed no more"
        );
        assert_eq!(
            note(&chain, "view", "fd_redeem", "2a"),
            ChainNote::Latched { round: 0, step: 1 }
        );
        assert_eq!(chain.rounds(), 1);
        assert_eq!(
            note(&chain, "desktop", "fd_grant", "1"),
            ChainNote::Latched { round: 1, step: 0 }
        );
        assert_eq!(chain.rounds(), 1, "a round counts once it ends");
    }

    #[test]
    fn only_the_captured_instance_completes_a_later_round() {
        let chain = SyscallChain::new(&DELEGATION, 1);
        for (comm, call) in DELEGATION {
            assert!(matches!(
                note(&chain, comm, call, "2a"),
                ChainNote::Latched { round: 0, .. }
            ));
        }
        assert_eq!(
            note(&chain, "desktop", "fd_grant", "1"),
            ChainNote::Latched { round: 1, step: 0 }
        );
        assert_eq!(note(&chain, "view", "fd_redeem", "2b"), ChainNote::Foreign);
        assert_eq!(chain.rounds(), 1, "a second viewer completes nothing");
        assert_eq!(
            note(&chain, "view", "fd_redeem", "2a"),
            ChainNote::Unrelated,
            "the round started again, so a grant is owed"
        );
        for (comm, call) in DELEGATION {
            assert!(matches!(
                note(&chain, comm, call, "2a"),
                ChainNote::Latched { round: 1, .. }
            ));
        }
        assert_eq!(chain.rounds(), 2);
    }

    #[test]
    fn an_instance_step_naming_no_readable_task_is_refused() {
        for task in ["", "not hex", "0"] {
            let chain = SyscallChain::new(&DELEGATION, 1);
            assert_eq!(
                note(&chain, "desktop", "fd_grant", "1"),
                ChainNote::Latched { round: 0, step: 0 }
            );
            assert_eq!(
                note(&chain, "view", "fd_redeem", task),
                ChainNote::Foreign,
                "{task:?}"
            );
            assert_eq!(chain.rounds(), 0);
        }
    }

    #[test]
    fn a_marker_carries_its_message_and_nothing_else() {
        let event = marker("FILEPICKS step");
        assert_eq!(event.message, "FILEPICKS step");
        assert_eq!(event.level, Level::Info);
        assert!(event.fields.is_empty());
    }
}
