//! The `Run` entry-point binary of the `init` application bundle
//! (`plans/PI.md` P6b).
//!
//! This is the program the kernel spawns as PID 1 once it reaches user mode
//! (`plans/PI.md` P6c). It is a **pure-Rust** program: TAIRiX is Rust-only, so `init` links the Rust userland runtime
//! `tairix-rt` — never the C ABI (`crt0` + `abi-sys`), which exists solely
//! for programs **not** written in Rust. `tairix-rt`
//! provides `_start`, the per-process stack canary, the
//! panic handler, and the syscall wrappers; `tairix_rt::entry!` names this
//! program's `main`.
//!
//! `main` parses the compiled-in `startup::DEFAULT_CONFIG`, renders the
//! startup banner from the kernel-attested `boot_facts_get` machine
//! summary (version, installed memory, architecture, core count), writes
//! it to its inherited standard output (fd 1) through the shared
//! `tairix_rt::io` layer over the `abi-v1` `stream_write` syscall
//! (`init` binds to the stream, never a device), then **supervises** the
//! user's sessions: one session program per installed text console
//! (`console_count`, each spawned onto its console by `spawn_in` with the
//! `service_attach` block — the video console when a display is active, else
//! the discovered UART, `plans/PI.md` P11), reaped with wait-any and relaunched
//! on their own consoles ([`supervisor`]). The runtime routes `main`'s return
//! value through the `exit` syscall.
//!
//! It drives the sibling `tairix-init` engine over the kernel through the
//! runtime, with its compiled-in startup description parsed beside it in
//! [`startup`] and host-tested there. The binary is built position-independent
//! and converted to an `rxe` blob by the consuming boot path (`plans/PI.md`
//! P6c). On the host it is an inert stub so `cargo build --workspace`, clippy,
//! and fmt still cover the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

mod startup;
mod supervisor;

/// How many control calls one caller may hold on either administrative
/// endpoint before the kernel refuses it more.
///
/// A control tool call is synchronous and PID 1 answers one per wakeup, so a
/// caller holds one per calling thread; only an administrator can reach these
/// endpoints at all.
const CONTROL_QUEUE_DEPTH: usize = 4;

/// How many activation calls one client may have waiting at once.
///
/// A client waits on the activation endpoint while its service starts, one
/// call per waiting thread. How many any one service may have waiting is the
/// engine's own per-service bound, which every client's waits count against
/// and which a flood meets — refused with `QueueFull` and audited by the
/// manager — so this only keeps one client from filling that bound alone.
const ACTIVATION_QUEUE_DEPTH: usize = 4;

/// How many readiness notices one service may have outstanding at once.
///
/// Each service reports itself, the notice is answered in the wakeup that
/// receives it, and a blocking notice waits for its predecessor rather than
/// being refused, so a service needs one in flight and room for the next.
const NOTICE_QUEUE_DEPTH: usize = 2;

// A depth the kernel refuses is a bind PID 1 cannot make, which ends the
// boot; caught here rather than at the first boot after a bound moves.
const _: () = assert!(ACTIVATION_QUEUE_DEPTH <= tairix_abi::ipc::IPC_SENDER_DEPTH_MAX);
const _: () = assert!(NOTICE_QUEUE_DEPTH <= tairix_abi::ipc::IPC_SENDER_DEPTH_MAX);
const _: () = assert!(CONTROL_QUEUE_DEPTH <= tairix_abi::ipc::IPC_SENDER_DEPTH_MAX);

// --- Pure-Rust program --------------------------------------------------
#[cfg(freestanding)]
mod program {
    extern crate alloc;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use tairix_abi::service_control::{
        encode_class_reply, encode_enrol_reply, encode_error_reply, encode_introspect_reply,
        ServiceActivationOp, ServiceActivationRequest, ServiceControlRequest, ServiceEnrolRequest,
        ServiceIntrospectRequest,
    };
    use tairix_abi::{
        ActivationMode, CapabilityId, Duration64, Errno, NoticeTopic, ReadyCondition,
        ServiceNotice, ServiceState, Signal, WaitSetOp, WaitSourceKind,
    };
    use tairix_caps::CapabilitySet;
    use tairix_enrolment::{EnrolError, Enrolment, EnrolmentOverride};
    use tairix_init::{
        events, service_attach, ActivateError, ActivationOutcome, AuthorityScope, ClientId,
        ControlError, Init, InitConfig, LoopReaper, NotifyError, ParkOutcome, Pid, ReapedChild,
        ServiceSender, ServiceSpec, Spawner, Stopper,
    };
    use tairix_log::{Event, FieldValue, Sink};
    use tairix_rt::changenotice::ChangeNotice;
    use tairix_rt::io::{Stderr, Stdout, Write};
    use tairix_rt::LogSink;
    use tairix_soundtheme::cue::RtCuePost;
    use tairix_soundtheme::{Answer, PostedCues, SoundEvent, CUE_ANSWER_DEADLINE_NS};

    // Aliased: the supervisor has its own `Launch` (a session to start on a
    // console), and these are floor-description entries.
    use crate::startup::{
        render_banner, service_name, Launch as FloorEntry, StartupConfig, BANNER_MAX,
        DEFAULT_CONFIG,
    };
    use crate::supervisor::{supervise, Launch, Outcome, Services, Sessions, Woke};

    /// Exit code when the compiled-in startup config does not parse, names a
    /// duplicate service, or forms an invalid dependency graph. A reserved,
    /// fail-closed value; the default config is well-formed and acyclic, so
    /// reaching this is a build defect, not a runtime input.
    const EXIT_CONFIG_INVALID: i32 = 70;

    /// Exit code when waiting on the sessions failed — the `wait` syscall
    /// returned a negative `-errno` (the supervisor cannot reap the children
    /// it spawned). A reserved, fail-closed value
    /// distinct from [`EXIT_CONFIG_INVALID`] so the cause is unambiguous
    /// in the audit transcript.
    const EXIT_WAIT_FAILED: i32 = 72;

    /// Exit code when no console's session could stay up and no service is
    /// running: every console consumed its relaunch budget without a session
    /// ever blocking, so the supervisor stops rather than relaunching forever.
    const EXIT_SESSION_EXHAUSTED: i32 = 73;

    /// Exit code when the kernel reports no installed console (or refuses
    /// the count): there is nothing a session could attach its standard
    /// streams to, so PID 1 reports the system unusable fail-closed rather than spawning stream-less sessions.
    const EXIT_NO_CONSOLES: i32 = 74;

    /// Exit code when PID 1 could not create the wait-set it supervises from,
    /// or could not bind the service-control endpoint. A reserved, fail-closed
    /// value distinct from the other exits so the cause is unambiguous in the
    /// transcript: without the wait-set there is no park to multiplex sessions,
    /// control, and timers over.
    const EXIT_WAITSET_FAILED: i32 = 75;

    /// The primary console index services attach their standard streams to
    /// (for their fd 2 diagnostics). Sessions fan out across every console;
    /// a service has no console of its own, so it takes console 0.
    const SERVICE_CONSOLE: u64 = 0;

    /// Register the compiled-in bootstrap floor and the enrolment-governed
    /// tier, reporting `false` (with its reason on the diagnostic stream) if
    /// either is structurally invalid.
    ///
    /// The floor is registered unconditionally: those services exist below the
    /// registration store, so no enrolment record could govern them. The
    /// enrolled tier is registered only where the effective enrolment enables
    /// it; at boot that is the image's layer alone, because the
    /// administrator's overrides live on the root volume, so the manager
    /// boots on the image's decision and narrows to the administrator's as soon
    /// as that document appears.
    fn register_startup_services(engine: &mut Init<'_>, config: &StartupConfig<'_>) -> bool {
        for entry in config.services() {
            let spec = floor_spec(entry);
            if engine.register(spec).is_err() {
                // Two floor services resolved to the same name — a defect in
                // the compiled-in `DEFAULT_CONFIG`, not a runtime input.
                let _ = Stderr.write_fmt(format_args!(
                    "init: duplicate service name for {}; refusing to boot a surprising system\n",
                    entry.path
                ));
                return false;
            }
        }
        let enrolled: Vec<ServiceSpec> = config.enrolled().iter().map(floor_spec).collect();
        // The image's layer is the `enrolled` tier itself, less what ships
        // `default=off`. It cannot come off disk, because a document under
        // `/System` is not reliably readable at the instant PID 1 must decide
        // what to bring up; the administrator's layer is adopted as soon as
        // the root that holds it is.
        let Ok(vendor) = Enrolment::of(config.enabled_by_image()) else {
            let _ = Stderr.write_fmt(format_args!(
                "init: an enrolled service's name is not a valid identifier; refusing to boot\n"
            ));
            return false;
        };
        if engine.register_enrolled(enrolled, vendor, None).is_err() {
            let _ = Stderr.write_fmt(format_args!(
                "init: an enrolled service clashes with the boot floor or is out of scope; refusing to boot\n"
            ));
            return false;
        }
        for entry in config.ondemand() {
            let spec =
                floor_spec(entry).with_activation(ActivationMode::on_demand(ONDEMAND_LINGER));
            if engine.register(spec).is_err() {
                let _ = Stderr.write_fmt(format_args!(
                    "init: duplicate service name for {}; refusing to boot a surprising system\n",
                    entry.path
                ));
                return false;
            }
        }
        true
    }

    /// The manager's spec for one floor-description entry.
    ///
    /// The directive is the floor's unit metadata, so everything it
    /// declares — the account, the liveness interval, the restart policy,
    /// the conditions, the readiness window, the orders — is applied here
    /// rather than special-cased per service. A discovered bundle takes the
    /// fields its signed manifest carries through `ServiceSpec::from_manifest`;
    /// a manifest states no order or readiness window, which are the floor's
    /// alone.
    fn floor_spec(entry: &FloorEntry<'_>) -> ServiceSpec {
        ServiceSpec::new(service_name(entry.path), entry.path, entry.uid, Vec::new())
            .with_watchdog(entry.watchdog)
            .with_restart(entry.restart)
            .with_readiness(entry.readiness)
            .with_ready_within(entry.ready_within)
            .requiring(entry.requires.iter().collect::<Vec<_>>())
            .providing(entry.provides.iter().collect::<Vec<_>>())
            .ordered_after(entry.after().map(String::from).collect::<Vec<_>>())
            .in_class(entry.class)
    }

    /// The engine's audit sink, which also states at the console each
    /// service it could not bring up and each the administrator's record
    /// stopped: one refused service (a stale or mis-signed bundle) must not
    /// take the rest of the system down with it, and must not go unseen.
    struct ConsoleSink;

    impl Sink for ConsoleSink {
        fn write_event(&self, event: &Event<'_>) {
            LogSink.write_event(event);
            let field = |key| {
                event.fields.iter().find_map(|field| match field.value {
                    FieldValue::Str(text) if field.key == key => Some(text),
                    _ => None,
                })
            };
            let service = field("service").unwrap_or("?");
            let reason = field("reason").unwrap_or("?");
            let (colon, errno) = field("errno").map_or(("", ""), |errno| (": ", errno));
            let _ = match event.id {
                events::SERVICE_START_FAILED | events::SERVICE_SKIPPED => {
                    Stderr.write_fmt(format_args!(
                        "init: service {service} not started ({reason}{colon}{errno}); \
                         continuing without it\n"
                    ))
                }
                events::SERVICE_ENROLMENT_REVOKED => Stderr.write_fmt(format_args!(
                    "init: service {service} stopped: disabled by the administrator\n"
                )),
                _ => Ok(()),
            };
        }
    }

    /// How long an idle on-demand service is kept alive after its last
    /// client disconnects, before the manager stops it.
    ///
    /// A policy default for the compiled-in floor description, which has no
    /// room for a per-service figure; a discovered bundle names its own in
    /// its signed manifest. Half a minute is long enough that a desktop
    /// closing one window and opening another does not pay a relaunch, and
    /// short enough that a machine does not carry the service for a session
    /// that has finished with it.
    const ONDEMAND_LINGER: Duration64 = Duration64::from_secs(30);

    /// The production [`Spawner`]: launch a service's `Run` binary on the
    /// primary console as its own service account, in a session of its own.
    ///
    /// The kernel is the single capability authority — it verifies the signed
    /// bundle, resolves the account's ceiling, and grants
    /// `manifest ∩ ceiling` — so this seam passes only the path and the
    /// account uid, never a capability set. A refused load surfaces as the
    /// kernel's `-errno`, which the engine audits with the refusal.
    struct RtSpawner;

    impl Spawner for RtSpawner {
        fn spawn(&self, spec: &ServiceSpec) -> Result<Pid, Errno> {
            let ret = tairix_rt::spawn_in(
                spec.binary_path().as_bytes(),
                &service_attach(SERVICE_CONSOLE, spec.account(), spec.limits()),
            );
            if ret < 0 {
                Err(Errno::from_syscall(ret))
            } else {
                // A non-negative kernel result is a valid pid.
                #[allow(clippy::cast_sign_loss)]
                Ok(Pid::new(ret as u64))
            }
        }
    }

    /// Deliver `signal` to `pid`, mapping the kernel's `-errno` to a typed
    /// [`Errno`]. A pid that does not fit the syscall's signed argument is
    /// out of range (fail closed) rather than truncated.
    fn signal_pid(pid: Pid, signal: Signal) -> Result<(), Errno> {
        let signed = i64::try_from(pid.as_u64()).map_err(|_| Errno::OutOfRange)?;
        let ret = tairix_rt::signal(signed, signal);
        if ret < 0 {
            Err(Errno::from_syscall(ret))
        } else {
            Ok(())
        }
    }

    /// The production [`Stopper`]: graceful [`Signal::Terminate`] then, only
    /// after the grace period, [`Signal::Kill`]. Never a blind kill.
    struct RtStopper;

    impl Stopper for RtStopper {
        fn request_stop(&self, pid: Pid) -> Result<(), Errno> {
            signal_pid(pid, Signal::Terminate)
        }
        fn force_terminate(&self, pid: Pid) -> Result<(), Errno> {
            signal_pid(pid, Signal::Kill)
        }
    }

    /// Read the administrator's override layer off the mounted root volume:
    /// the empty layer where it holds none, or why a document that is there
    /// could not be read, so nothing is written over it.
    ///
    /// A document that is present but malformed — oversize, not UTF-8, or
    /// refused by the grammar — resolves to the empty layer: obey the signed
    /// image.
    fn read_overrides() -> Result<EnrolmentOverride, Errno> {
        let malformed = || Ok(EnrolmentOverride::empty());
        let file = match tairix_rt::open(tairix_abi::SERVICE_OVERRIDES_PATH.as_bytes()) {
            Ok(file) => file,
            Err(raw) => {
                return match Errno::from_syscall(raw) {
                    Errno::NotFound => Ok(EnrolmentOverride::empty()),
                    err => Err(err),
                };
            }
        };
        let bytes = tairix_rt::read_fd_to_end(file.fd(), tairix_enrolment::MAX_DOCUMENT_LEN)
            .map_err(Errno::from_syscall)?;
        // The reader answers *past* the cap, so an oversize document is
        // refused whole rather than parsed as a shortened one.
        if bytes.len() > tairix_enrolment::MAX_DOCUMENT_LEN {
            return malformed();
        }
        let Ok(text) = core::str::from_utf8(&bytes) else {
            return malformed();
        };
        match EnrolmentOverride::parse(text) {
            Ok(overrides) => Ok(overrides),
            // Not a document the administrator wrote wrong, so it is read
            // again later rather than adopted as empty: an empty layer would
            // let the next change replace their record with one built over
            // nothing.
            Err(refusal) if refusal.kind == EnrolError::OutOfMemory => Err(Errno::OutOfMemory),
            Err(_) => malformed(),
        }
    }

    /// Whether the writable root is mounted: before the unlock every path it
    /// backs, `/` among them, fails closed.
    fn writable_root_mounted() -> bool {
        tairix_rt::Dir::open(b"/").is_ok()
    }

    /// Persist the administrator's override document, creating its directory
    /// if the volume was laid out before this manager existed.
    ///
    /// A crash leaves the old document or the new one and never a torn mix,
    /// which would be refused and bring back every service the administrator
    /// disabled.
    fn write_overrides(text: &str) -> Result<(), Errno> {
        tairix_rt::replace_file(
            tairix_abi::SERVICE_OVERRIDES_PATH,
            text.as_bytes(),
            tairix_rt::ParentDir::CreatedIfMissing,
            tairix_abi::fs::FS_NEW_FILE_MODE,
        )
    }

    /// The [`Services`] backing over the live [`Init`] engine: PID 1's
    /// service-manager half.
    ///
    /// The session supervisor hands every reaped pid that is not one of its
    /// own login sessions to [`on_child_exit`](Services::on_child_exit),
    /// which deposits it in the engine's [`LoopReaper`] and drives one
    /// [`Init::reap`] — no second `wait` — so the engine classifies it (a
    /// known service exit applying its restart policy, or an untracked
    /// child). The engine and this seam share the same `reaper` by reference;
    /// single-threaded PID 1 never overlaps a borrow.
    struct EngineServices<'a, 'cfg> {
        engine: &'a mut Init<'cfg>,
        reaper: &'a LoopReaper,
        /// Whether the writable root has been seen mounted, which asserted
        /// the filesystems' readiness and adopted the administrator's
        /// enrolment overrides once.
        mounted: bool,
        /// Whether the machine's start sound has been asked for.
        start_sounded: bool,
        /// Call tickets of clients the engine parked, awaiting their
        /// service's readiness.
        parked: tairix_init::parked::ParkedClients,
        /// The boot floor's service names: the machine has started once all
        /// of them have settled.
        floor: Vec<String>,
        /// The machine's start sound, posted so the sound authority never
        /// stalls the loop that owes every other endpoint an answer.
        cues: PostedCues,
        cue_post: RtCuePost,
        /// The `Services` notice, and the count it resumed from.
        services_notice: (ChangeNotice, u64),
    }

    impl Services for EngineServices<'_, '_> {
        fn on_child_exit(&mut self, pid: u64, exit_code: i32) {
            self.reaper.deposit(ReapedChild {
                pid: Pid::new(pid),
                exit_code,
            });
            // The monotonic clock feeds the engine's restart-backoff and
            // grace deadlines.
            let now = Duration64::from_nanos(tairix_rt::clock_get());
            self.engine.reap(now);
            // An exit resolves every park on the service that died — as an
            // abandonment, or as a connection if a restart carried it back
            // to ready.
            self.release_parked_clients();
            self.settled(now);
        }

        fn any_running(&self) -> bool {
            self.engine.running_count() > 0
        }

        fn next_timeout_ns(&mut self) -> u64 {
            let Some(at) = self
                .engine
                .next_deadline()
                .map(|d| d.saturating_total_nanos())
            else {
                return tairix_abi::NO_TIMEOUT_NS;
            };
            // The deadlines are absolute monotonic instants and the park takes
            // a relative span, so an already-lapsed deadline is a zero-length
            // wait that returns at once and is served on the next turn. That
            // cannot spin: `expire_due` consumes or drops every deadline it
            // finds lapsed, so the same wakeup is never served twice.
            at.saturating_sub(tairix_rt::clock_get())
        }

        fn serve_control(&mut self) {
            let mut request = [0u8; tairix_abi::service_control::REQUEST_LEN];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(
                tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
                &mut request,
                &mut ticket,
            ) else {
                // The readiness peek raced another drain, or the kernel
                // refused. There is nothing to answer and no ticket to
                // release, so the loop simply parks again.
                return;
            };

            let now = Duration64::from_nanos(tairix_rt::clock_get());
            let mut reply = [0u8; tairix_abi::service_control::REPLY_LEN];
            // A malformed frame is answered with the decoder's own refusal
            // rather than dropped: the caller is waiting synchronously, and
            // leaving it parked would be a denial of service against a
            // principal that reached a gated endpoint legitimately.
            let outcome = ServiceControlRequest::decode(&request[..len])
                .and_then(|req| self.engine.control(req, now).map_err(ControlError::errno));
            let written = match outcome {
                Ok(state) => tairix_abi::service_control::encode_reply(&mut reply, state),
                Err(err) => encode_error_reply(&mut reply, err),
            };
            // The buffer is `REPLY_LEN`, which both encoders fit, so the
            // encode cannot fail — but the caller is parked on this ticket, so
            // it is answered whatever happened rather than left waiting. A
            // zero-length frame decodes as a refusal on the client side, which
            // is the fail-closed direction.
            let _ = tairix_rt::call_reply(
                tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
                ticket,
                &reply[..written.unwrap_or(0)],
            );
            self.settled(now);
        }

        fn serve_enrol(&mut self) {
            let mut request = [0u8; tairix_abi::service_control::REQUEST_LEN];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(
                tairix_abi::service_control::SERVICE_ENROL_ENDPOINT,
                &mut request,
                &mut ticket,
            ) else {
                return;
            };

            let now = Duration64::from_nanos(tairix_rt::clock_get());
            let mut reply = [0u8; tairix_abi::service_control::ENROL_REPLY_LEN];
            // A malformed frame is answered rather than dropped, for the same
            // reason the control endpoint answers one: the caller is parked
            // synchronously and a silent drop would deny a legitimate
            // principal.
            let outcome = ServiceEnrolRequest::decode(&request[..len]).and_then(|req| {
                self.engine
                    .enrol_control(req, now, write_overrides)
                    .map_err(ControlError::errno)
            });
            let written = match outcome {
                Ok(report) => encode_enrol_reply(&mut reply, report.enrolment, report.outcome),
                Err(err) => encode_error_reply(&mut reply, err),
            };
            let _ = tairix_rt::call_reply(
                tairix_abi::service_control::SERVICE_ENROL_ENDPOINT,
                ticket,
                &reply[..written.unwrap_or(0)],
            );
            self.settled(now);
        }

        fn serve_introspect(&mut self) {
            const ENDPOINT: u64 = tairix_abi::service_control::SERVICE_INTROSPECT_ENDPOINT;
            let mut request = [0u8; tairix_abi::service_control::REQUEST_LEN];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(ENDPOINT, &mut request, &mut ticket) else {
                return;
            };
            let mut reply = [0u8; tairix_abi::service_control::INTROSPECT_MAX_REPLY];
            let written = match ServiceIntrospectRequest::decode(&request[..len]) {
                Ok(ServiceIntrospectRequest::Standing { name }) => {
                    match self.engine.standing(name).map_err(ControlError::errno) {
                        Ok(standing) => encode_introspect_reply(&mut reply, standing),
                        Err(err) => encode_error_reply(&mut reply, err),
                    }
                }
                Ok(ServiceIntrospectRequest::Class { class }) => {
                    match tairix_abi::ServiceClass::of(self.engine.class_members(class)) {
                        Ok(members) => encode_class_reply(&mut reply, &members),
                        Err(err) => encode_error_reply(&mut reply, err),
                    }
                }
                Err(err) => encode_error_reply(&mut reply, err),
            };
            // Answered whatever happened, since the caller is parked on it.
            let _ = tairix_rt::call_reply(ENDPOINT, ticket, &reply[..written.unwrap_or(0)]);
        }

        fn serve_activation(&mut self) {
            const ENDPOINT: u64 = tairix_abi::service_control::SERVICE_ACTIVATION_ENDPOINT;
            let mut request = [0u8; tairix_abi::service_control::REQUEST_LEN];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(ENDPOINT, &mut request, &mut ticket) else {
                return;
            };

            let now = Duration64::from_nanos(tairix_rt::clock_get());
            match self.activate(&request[..len], ticket, now) {
                // The client is parked; its ticket is answered once the
                // service reports ready, so nothing is replied here.
                Ok(None) => {}
                Ok(Some(state)) => Self::reply_state(ENDPOINT, ticket, Ok(state)),
                Err(err) => Self::reply_state(ENDPOINT, ticket, Err(err)),
            }
            self.release_parked_clients();
            self.settled(now);
        }

        fn serve_notice(&mut self) {
            let mut frame = [0u8; ServiceNotice::WIRE_LEN];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(NOTICE_ENDPOINT, &mut frame, &mut ticket)
            else {
                return;
            };

            let now = Duration64::from_nanos(tairix_rt::clock_get());
            let answer = self.apply_notice(&frame[..len], ticket, now);
            // The sender is parked on this ticket, so it is answered whether
            // the manager accepted the notice or refused it: a service that
            // announced readiness the manager did not record must learn so
            // rather than serve behind a dependency gate that never opens,
            // and one whose renewal was refused must learn to stop renewing
            // rather than call into the manager for ever.
            Self::reply_notice(ticket, answer);
            // A service reaching ready is what releases whoever was parked
            // waiting for it — this is the wake the whole on-demand path
            // turns on.
            self.release_parked_clients();
            self.settled(now);
        }

        fn expire_deadlines(&mut self) {
            let now = Duration64::from_nanos(tairix_rt::clock_get());
            self.engine.expire_due(now);
            // A lapsed deadline can restart a service into readiness, which
            // releases whoever was parked waiting for it.
            self.release_parked_clients();
            self.settled(now);
        }

        fn serve_cue(&mut self) {
            self.cues.collect(&mut self.cue_post, |event, answer| {
                if let Err(err) = answer {
                    let _ = Stderr.write_fmt(format_args!(
                        "init: {} sound refused ({err:?})\n",
                        event.name()
                    ));
                }
            });
        }

        fn serve_mounts(&mut self) {
            if (self.mounted && self.engine.overrides_read()) || !writable_root_mounted() {
                return;
            }
            let now = Duration64::from_nanos(tairix_rt::clock_get());
            // The administrator's layer narrows what the image's enrolled
            // the moment the root holding it is up. One that is there but
            // will not read leaves the image's standing and every change
            // refused, rather than written over a record nobody has seen,
            // and is read again on the next change to the mounts.
            if !self.engine.overrides_read() {
                match read_overrides() {
                    Ok(overrides) => self.engine.adopt_overrides(overrides, now),
                    Err(err) => {
                        let _ = Stderr.write_fmt(format_args!(
                            "init: the administrator's service overrides could not be read ({err:?}); the image's enrolment stands\n"
                        ));
                    }
                }
            }
            if self.mounted {
                return;
            }
            self.mounted = true;
            self.engine
                .satisfy_condition(ReadyCondition::FilesystemsMounted);
            self.release_parked_clients();
            self.settled(now);
        }
    }

    impl EngineServices<'_, '_> {
        /// Mark the machine started once its floor has settled, sound its
        /// start once it is also ready for a user, then arm the watchdogs
        /// whatever the event left running.
        ///
        /// Ready for a user is the floor settled — the hardware present at
        /// boot among it — and the filesystems mounted: the root volume is
        /// up, so a user may log in and the machine's own sound policy, which
        /// lives on that volume, can be read. The sound is asked for once.
        fn settled(&mut self, now: Duration64) {
            if self
                .engine
                .complete_boot(self.floor.iter().map(String::as_str))
            {
                self.release_parked_clients();
            }
            let (notice, base) = &mut self.services_notice;
            if let Err(err) = notice.announce(base.wrapping_add(self.engine.moves())) {
                let _ = Stderr.write_fmt(format_args!(
                    "init: the services notice was refused ({err:?}); a service's standing is \
                     still read through the service-state query\n"
                ));
            }
            if !self.start_sounded
                && self
                    .engine
                    .condition_satisfied(ReadyCondition::BootComplete)
                && self
                    .engine
                    .condition_satisfied(ReadyCondition::FilesystemsMounted)
            {
                self.start_sounded = true;
                if let Err(err) = self.cues.post(
                    &mut self.cue_post,
                    SoundEvent::Startup,
                    Answer::Started,
                    CUE_ANSWER_DEADLINE_NS,
                ) {
                    let _ = Stderr.write_fmt(format_args!(
                        "init: start sound not cued ({err:?}); booting on\n"
                    ));
                }
            }
            self.engine.arm_watchdogs(now);
            self.engine.arm_readiness(now);
        }

        /// Serve one decoded activation frame, answering with the service's
        /// resulting state — or `None` when the client has been parked and
        /// its ticket is owed a later reply.
        ///
        /// The caller's identity and authority are read from the call's
        /// kernel-attested origin, never from the frame, so a client can
        /// neither claim another principal's connection nor widen the
        /// authority its connect is checked against.
        fn activate(
            &mut self,
            frame: &[u8],
            ticket: u64,
            now: Duration64,
        ) -> Result<Option<ServiceState>, Errno> {
            let request = ServiceActivationRequest::decode(frame)?;
            let origin = tairix_rt::peer_origin(ACTIVATION_ENDPOINT, ticket)?;
            let client = ClientId::new(origin.proc_id());
            let held = CapabilitySet::from_le_bytes(origin.capabilities().as_bytes())?;
            match request.op {
                ServiceActivationOp::Connect => {
                    let room = self.parked.make_room()?;
                    match self
                        .engine
                        .connect(request.name, &held, client)
                        .map_err(ActivateError::errno)?
                    {
                        ActivationOutcome::Connected => {
                            Ok(Some(self.state_for_reply(request.name)?))
                        }
                        ActivationOutcome::Queued(service) => {
                            self.parked.park(room, service, client, ticket);
                            Ok(None)
                        }
                    }
                }
                ServiceActivationOp::Disconnect => {
                    self.engine
                        .disconnect(request.name, client, now)
                        .map_err(ActivateError::errno)?;
                    Ok(Some(self.state_for_reply(request.name)?))
                }
            }
        }

        /// Apply one decoded self-report, answering with the sending
        /// service's resulting state and the watchdog interval it is being
        /// held to.
        ///
        /// The frame names no service: the manager resolves one from the
        /// call's kernel-attested origin, so a principal can only ever move
        /// its own service and a sender matching none is refused outright.
        /// A lifecycle transition and a liveness renewal resolve against
        /// different states — starting and running respectively — which is
        /// the engine's rule, not this transport's.
        fn apply_notice(
            &mut self,
            frame: &[u8],
            ticket: u64,
            now: Duration64,
        ) -> Result<(ServiceState, Duration64), Errno> {
            let notice = ServiceNotice::from_bytes(frame)?;
            let origin = tairix_rt::peer_origin(NOTICE_ENDPOINT, ticket)?;
            let sender = ServiceSender {
                pid: Pid::new(origin.pid()),
                account: origin.uid(),
            };
            // The announcement is also what establishes the service's
            // renewal cadence, so it is answered with the same pair a
            // renewal is: one reply shape for the endpoint, and a
            // `notify`-ready service needs no second call to learn it.
            let answer = match notice {
                ServiceNotice::Alive => self.engine.heartbeat_sender(sender, now),
                ServiceNotice::Lifecycle(signal) => self.engine.notify_sender(sender, signal),
            }
            .map_err(NotifyError::errno)?;
            Ok((answer.state, answer.watchdog))
        }

        /// The state to report for a service the engine has just accepted a
        /// request against. Absent means the registry changed underneath the
        /// call, which is answered as a refusal rather than a guess.
        fn state_for_reply(&self, name: &str) -> Result<ServiceState, Errno> {
            self.engine.state_of(name).ok_or(Errno::NotFound)
        }

        /// Answer every client whose park the engine has since resolved.
        ///
        /// Draining is the whole wake: the engine reports each parked client
        /// once — connected, or abandoned because its service is not coming
        /// — and the reply releases its `ipc_call` either way.
        ///
        /// One report can owe *several* tickets. The engine parks a client
        /// identity, and a second thread of the same process connecting to
        /// the same service is deduplicated into that one park while still
        /// holding a call of its own; every such ticket gets the report's
        /// answer, because it is equally true of all of them. Answering only
        /// the first would leave the rest blocked for ever.
        fn release_parked_clients(&mut self) {
            let parked = &mut self.parked;
            self.engine.drain_released_clients(|released, state| {
                let answer = match released.outcome {
                    ParkOutcome::Connected => Ok(state),
                    // The service died, failed, or the client withdrew: there
                    // is no connection to hand back, so the caller is refused
                    // rather than left blocked on one that is not coming. The
                    // same retryable answer a synchronous connect gets when
                    // the service is not in a state to serve it — a restart
                    // may well make the next attempt succeed.
                    ParkOutcome::Abandoned => Err(Errno::Busy),
                };
                parked.take(released.client, released.service, |ticket| {
                    Self::reply_state(ACTIVATION_ENDPOINT, ticket, answer);
                });
            });
        }

        /// Encode and send one notice reply: the sender's resulting state
        /// and the watchdog interval the manager holds it to.
        ///
        /// A wider reply than the other three endpoints', because a service
        /// reporting on itself is the one caller that needs something back
        /// beyond the outcome — the cadence it must renew at.
        fn reply_notice(ticket: u64, answer: Result<(ServiceState, Duration64), Errno>) {
            let mut reply = [0u8; tairix_abi::service_control::NOTICE_REPLY_LEN];
            let written = match answer {
                Ok((state, watchdog)) => {
                    tairix_abi::service_control::encode_notice_reply(&mut reply, state, watchdog)
                }
                Err(err) => encode_error_reply(&mut reply, err),
            };
            let _ = tairix_rt::call_reply(NOTICE_ENDPOINT, ticket, &reply[..written.unwrap_or(0)]);
        }

        /// Encode and send one status-framed reply. A caller blocked on a
        /// ticket is always answered, so an encode that somehow did not fit
        /// still sends a zero-length frame, which the client decodes as a
        /// refusal.
        fn reply_state(endpoint: u64, ticket: u64, answer: Result<ServiceState, Errno>) {
            let mut reply = [0u8; tairix_abi::service_control::REPLY_LEN];
            let written = match answer {
                Ok(state) => tairix_abi::service_control::encode_reply(&mut reply, state),
                Err(err) => encode_error_reply(&mut reply, err),
            };
            let _ = tairix_rt::call_reply(endpoint, ticket, &reply[..written.unwrap_or(0)]);
        }
    }

    /// The reserved endpoint clients broker their connections over.
    const ACTIVATION_ENDPOINT: u64 = tairix_abi::service_control::SERVICE_ACTIVATION_ENDPOINT;

    /// The reserved endpoint a service announces its own readiness over.
    const NOTICE_ENDPOINT: u64 = tairix_abi::service_control::SERVICE_NOTICE_ENDPOINT;

    /// Wait-set token identifying the service-control endpoint member.
    const TOKEN_CONTROL: u64 = 1;

    /// Wait-set token identifying the any-child member.
    const TOKEN_CHILD: u64 = 2;

    /// Wait-set token identifying the service-enrolment endpoint member.
    const TOKEN_ENROL: u64 = 3;

    /// Wait-set token for "the service-activation endpoint has a request".
    const TOKEN_ACTIVATION: u64 = 4;

    /// Wait-set token for "a service has announced its own readiness".
    const TOKEN_NOTICE: u64 = 5;

    /// Wait-set token for "a posted cue was answered".
    const TOKEN_CUE: u64 = 6;

    /// Wait-set token for "the mount table moved".
    const TOKEN_MOUNTS: u64 = 7;

    /// Wait-set token for the service-introspection endpoint.
    const TOKEN_INTROSPECT: u64 = 8;

    /// The production [`Sessions`] backing: the real `tairix-rt` syscall
    /// wrappers (`console_count`, and `spawn_in` with the console-selecting
    /// `service_attach` block) over the wait-set PID 1 parks on. The per-console session table lives on
    /// `main`'s stack inside [`supervise`].
    struct RtSessions {
        /// The wait-set handle carrying the control-endpoint and any-child
        /// members.
        set: u64,
    }

    impl RtSessions {
        /// Create the wait-set and enrol both members, or report the kernel's
        /// `-errno`.
        ///
        /// Both control endpoints are created here rather than by a separate
        /// service because PID 1 *is* the system service manager: each is
        /// bound restricted-sender, so the kernel refuses a call from a task
        /// without `CAP_SERVICE_CONTROL` and the engine never re-checks a
        /// caller-supplied claim.
        fn new() -> Result<Self, i64> {
            for (endpoint, reply_len) in [
                (
                    tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
                    tairix_abi::service_control::REPLY_LEN,
                ),
                (
                    tairix_abi::service_control::SERVICE_ENROL_ENDPOINT,
                    tairix_abi::service_control::ENROL_REPLY_LEN,
                ),
            ] {
                let created = tairix_rt::call_create(
                    endpoint,
                    &control_send_caps(),
                    &CapabilitySet::empty(),
                    tairix_abi::service_control::REQUEST_LEN,
                    reply_len,
                    crate::CONTROL_QUEUE_DEPTH,
                );
                if created != 0 {
                    return Err(created);
                }
            }
            // A service's standing is read through the System Information API
            // alone: only the information service may reach this endpoint.
            let created = tairix_rt::call_create(
                tairix_abi::service_control::SERVICE_INTROSPECT_ENDPOINT,
                &introspect_send_caps(),
                &CapabilitySet::empty(),
                tairix_abi::service_control::REQUEST_LEN,
                tairix_abi::service_control::INTROSPECT_MAX_REPLY,
                crate::CONTROL_QUEUE_DEPTH,
            );
            if created != 0 {
                return Err(created);
            }
            // The activation endpoint carries no send restriction: any
            // principal may *ask* to use a shared service, and what decides
            // the answer is the per-service connect capability the engine
            // checks against the caller's attested authority. Restricting
            // the endpoint instead would gate every service behind one
            // capability and make the per-service gate unreachable.
            let created = tairix_rt::call_create(
                tairix_abi::service_control::SERVICE_ACTIVATION_ENDPOINT,
                &CapabilitySet::empty(),
                &CapabilitySet::empty(),
                tairix_abi::service_control::REQUEST_LEN,
                tairix_abi::service_control::REPLY_LEN,
                crate::ACTIVATION_QUEUE_DEPTH,
            );
            if created != 0 {
                return Err(created);
            }
            // The notice endpoint is unrestricted for a stronger reason
            // still: a notice names no service, so reaching this endpoint
            // buys a principal nothing it could not already say about
            // itself. What decides the answer is the engine's match of the
            // call's attested origin against a service it is starting, and
            // no capability could express that.
            let created = tairix_rt::call_create(
                NOTICE_ENDPOINT,
                &CapabilitySet::empty(),
                &CapabilitySet::empty(),
                ServiceNotice::WIRE_LEN,
                tairix_abi::service_control::NOTICE_REPLY_LEN,
                crate::NOTICE_QUEUE_DEPTH,
            );
            if created != 0 {
                return Err(created);
            }
            let set = tairix_rt::waitset_create();
            if set < 0 {
                return Err(set);
            }
            // A non-negative kernel result is a valid handle.
            #[allow(clippy::cast_sign_loss)]
            let set = set as u64;
            for (kind, id, token) in [
                (
                    WaitSourceKind::Endpoint,
                    tairix_abi::service_control::SERVICE_CONTROL_ENDPOINT,
                    TOKEN_CONTROL,
                ),
                (
                    WaitSourceKind::Endpoint,
                    tairix_abi::service_control::SERVICE_ENROL_ENDPOINT,
                    TOKEN_ENROL,
                ),
                (
                    WaitSourceKind::Endpoint,
                    tairix_abi::service_control::SERVICE_INTROSPECT_ENDPOINT,
                    TOKEN_INTROSPECT,
                ),
                (
                    WaitSourceKind::Endpoint,
                    tairix_abi::service_control::SERVICE_ACTIVATION_ENDPOINT,
                    TOKEN_ACTIVATION,
                ),
                (WaitSourceKind::Endpoint, NOTICE_ENDPOINT, TOKEN_NOTICE),
                (
                    WaitSourceKind::Child,
                    tairix_abi::WAITSET_CHILD_ANY,
                    TOKEN_CHILD,
                ),
                (
                    WaitSourceKind::SystemNotice,
                    u64::from(NoticeTopic::Mounts.as_u32()),
                    TOKEN_MOUNTS,
                ),
            ] {
                let added = tairix_rt::waitset_ctl(set, WaitSetOp::Add, kind, id, token);
                if added != 0 {
                    return Err(added);
                }
            }
            Ok(Self { set })
        }
    }

    /// The capability a caller must hold to reach either control endpoint.
    ///
    /// One definition, used both to bind the endpoint and by the manifest
    /// pinning tests, so the gate and the tool's request cannot drift.
    fn control_send_caps() -> CapabilitySet {
        let mut caps = CapabilitySet::empty();
        caps.insert(CapabilityId::SERVICE_CONTROL);
        caps
    }

    /// The introspection endpoint's send gate: the information service's.
    fn introspect_send_caps() -> CapabilitySet {
        let mut caps = CapabilitySet::empty();
        caps.insert(CapabilityId::SYSINFO_INTROSPECT);
        caps
    }

    impl Sessions for RtSessions {
        fn console_count(&mut self) -> i64 {
            tairix_rt::console_count()
        }
        fn spawn_at(&mut self, path: &[u8], console: u32, uid: u32) -> i64 {
            // Switch the child onto its own service account at creation
            // (there is no setuid-self): the kernel gates the switch on
            // init's `CAP_SPAWN_AS_USER` and resolves the account's group
            // set and capability ceiling from the boot-installed identity
            // table, failing closed on an unknown uid.
            tairix_rt::spawn_in(path, &service_attach(u64::from(console), uid, &[]))
        }

        fn wait_next(&mut self, timeout_ns: u64, status: &mut i32) -> Woke {
            let mut token = 0u64;
            let woke = tairix_rt::waitset_wait(self.set, timeout_ns, &mut token);
            if woke < 0 {
                return match Errno::from_syscall(woke) {
                    Errno::TimedOut => Woke::Deadline,
                    refused if short_of_memory(refused) => Woke::Short,
                    _ => Woke::Failed,
                };
            }
            match token {
                TOKEN_CONTROL => Woke::Control,
                TOKEN_ENROL => Woke::Enrol,
                TOKEN_INTROSPECT => Woke::Introspect,
                TOKEN_ACTIVATION => Woke::Activation,
                TOKEN_NOTICE => Woke::Notice,
                TOKEN_CUE => Woke::Cue,
                TOKEN_MOUNTS => Woke::Mounts,
                TOKEN_CHILD => {
                    // A child member's readiness is a peek, so the reap is a
                    // separate non-blocking call — it must never park the one
                    // loop that also owes the control endpoint an answer. A
                    // reported-ready child that is then not reapable is a
                    // kernel-state inconsistency, not a quiet retry.
                    let reaped = tairix_rt::try_wait_exit(tairix_abi::WAIT_PID_ANY, status);
                    if reaped >= 0 {
                        Woke::Child(reaped.unsigned_abs())
                    } else if short_of_memory(Errno::from_syscall(reaped)) {
                        Woke::Short
                    } else {
                        Woke::Failed
                    }
                }
                _ => Woke::Failed,
            }
        }
        fn report_launch_failure(&mut self, path: &[u8], console: u32, err: i64) {
            // One terse line on the inherited diagnostic stream, so a
            // refused session is visible at the console instead of silently
            // absent. Best-effort: PID 1 boots on with the surviving
            // sessions whether or not the write lands, and the kernel's own
            // audit log already carries the refusal.
            let shown = core::str::from_utf8(path).unwrap_or("<non-utf8 path>");
            let _ = Stderr.write_fmt(format_args!(
                "init: launch of {shown} on console {console} refused (err {err}); continuing without it\n"
            ));
        }
        fn rest(&mut self, ns: u64, first: bool) {
            if first {
                let _ = Stderr.write_fmt(format_args!(
                    "init: the machine is too short of memory to wait on its events; \
                     resting and waiting again\n"
                ));
            }
            tairix_rt::park_ns(ns);
        }
    }

    /// Whether a wait refused with `refused` was refused for want of memory.
    ///
    /// Every buffer PID 1 hands its waits is its own and valid, so a bad
    /// address can only be a page of it the machine had no frame to back.
    fn short_of_memory(refused: Errno) -> bool {
        matches!(refused, Errno::OutOfMemory | Errno::BadAddress)
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime
    /// is set up and routes its return value through the `exit` syscall.
    ///
    /// Parses the compiled-in [`DEFAULT_CONFIG`], writes the machine-summary
    /// banner line to its inherited standard output (fd 1), brings the
    /// boot-floor services up through the [`Init`] service-manager engine in
    /// dependency order, then supervises one login session per discovered
    /// text console for the lifetime of PID 1, routing every other child's
    /// exit back to the engine ([`supervise`] — `plans/PI.md` P11,
    /// `plans/NEW-SERVICEMANAGER.md` SVC-A).
    ///
    /// The banner write is *gated*: `write_all` loops over benign short writes
    /// and fails closed only when the backing accepts nothing more (a missing
    /// `CAP_CONSOLE_WRITE`, an unresolved address space, an unestablished
    /// descriptor, or a closed-fail kernel path). PID 1 cannot usefully proceed
    /// without the console it was spawned to drive, so it parks fail-closed
    /// off the run queue (`tairix_rt::park_forever`) rather than supervising
    /// sessions on a console it never reached — a terminal park consuming no
    /// CPU, not a retry loop. A park the kernel refuses ends PID 1 with the
    /// wait-failed status, since with no console that is the only report left.
    fn main() -> i32 {
        // Pinned, no page of PID 1's is compressed out to need a frame back,
        // and its heap keeps what it has held: memory running short then
        // refuses one request rather than ending the system.
        let pinned = tairix_rt::mem_pin();
        if pinned < 0 {
            let _ = Stderr.write_fmt(format_args!(
                "init: memory not pinned ({}); running unpinned\n",
                Errno::from_syscall(pinned)
            ));
        }
        let Ok(config) = StartupConfig::parse(DEFAULT_CONFIG) else {
            return EXIT_CONFIG_INVALID;
        };
        // The banner's machine facts come from the kernel-attested
        // `boot_facts_get` answer. A refusal omits the machine-summary line
        // (never a fabricated machine shape) and states its reason on the
        // diagnostic stream — fail loud, degrade gracefully; PID 1 boots on
        // either way. The identity and RAM figure were already drawn by the
        // kernel's early-boot RAM self-test, so `init` never repeats them.
        let facts = match tairix_rt::boot_facts() {
            Ok(facts) => Some(facts),
            Err(err) => {
                let _ = Stderr.write_fmt(format_args!(
                    "init: boot facts unavailable (err {err}); the machine-summary line is omitted\n"
                ));
                None
            }
        };
        let mut banner_buf = [0u8; BANNER_MAX];
        let banner = render_banner(facts, &mut banner_buf);
        // The shared `tairix_rt::io` short-write loop, never an init-private
        // copy (the charter forbids that duplication).
        if Stdout.write_all(banner.as_bytes()).is_err() {
            // Terminal park off the run queue — a spinning halt would peg a
            // core for the life of the system. A park the kernel refuses ends
            // PID 1 with that status, the one report left without a console.
            let _ = tairix_rt::park_forever();
            return EXIT_WAIT_FAILED;
        }

        // Bring the boot-floor services up through the service-manager engine
        // (`plans/NEW-SERVICEMANAGER.md` SVC-A). PID 1 names only each
        // service's `Run` binary and its compiled-in service account
        // (`plans/USERS.md`); the kernel — the single capability authority —
        // verifies the signed bundle and grants `manifest ∩ ceiling` at load
        // time. The engine orders the floor by declared dependencies (the
        // floor has none, so all are immediate) and reaps and restarts them
        // per their manifest policy; the growable, discovery-registered tier
        // past the floor lands with the userland heap (SVC-3/SVC-4).
        let spawner = RtSpawner;
        let stopper = RtStopper;
        let reaper = LoopReaper::new();
        let sink = ConsoleSink;
        let mut engine = Init::new(InitConfig {
            spawner: &spawner,
            stopper: &stopper,
            reaper: &reaper,
            sink: &sink,
            // PID 1 is the single system service manager: it holds system
            // authority and manages the boot-floor services under their own
            // system service accounts. A per-user manager instance runs at
            // the confined `AuthorityScope::User` scope instead.
            scope: AuthorityScope::System,
        });
        // Bind the four endpoints and the wait-set *before* anything is
        // started. The wait-set is PID 1's only park — the control
        // endpoints, any-child readiness, and the one-shot deadlines all
        // wake it — and binding it here is also what makes the manager
        // answerable before it spawns a service that reports to it: a
        // service announcing readiness, or renewing its liveness, into an
        // endpoint that does not exist yet would be refused and would then
        // wait on a manager that never heard it. Without the wait-set there
        // is nothing to supervise sessions from, so a refusal is fatal and
        // says why rather than silently degrading to a wait on children.
        let mut sessions = match RtSessions::new() {
            Ok(sessions) => sessions,
            Err(err) => {
                let _ = Stderr.write_fmt(format_args!(
                    "init: service-control wait-set unavailable (err {err}); refusing to boot a system it cannot supervise\n"
                ));
                return EXIT_WAITSET_FAILED;
            }
        };
        if !register_startup_services(&mut engine, &config) {
            return EXIT_CONFIG_INVALID;
        }
        if let Err(err) = engine.start_all() {
            // A structurally invalid floor graph (missing dependency or a
            // cycle). The floor is acyclic, so this is a build defect; the
            // engine has already audited `GRAPH_REJECTED`.
            let _ = Stderr.write_fmt(format_args!(
                "init: boot-floor service graph rejected ({err:?}); refusing to boot\n"
            ));
            return EXIT_CONFIG_INVALID;
        }

        // Supervise one login session per console and route every other
        // reaped child — a service the engine started, or an untracked one —
        // back to the engine. The session table is a fixed stack
        // array; the engine owns the (heap-backed) service state.
        let mut services = EngineServices {
            engine: &mut engine,
            reaper: &reaper,
            mounted: false,
            start_sounded: false,
            parked: tairix_init::parked::ParkedClients::default(),
            floor: config
                .services()
                .iter()
                .map(|entry| service_name(entry.path).to_string())
                .collect(),
            cues: PostedCues::new(),
            cue_post: RtCuePost::new(sessions.set, TOKEN_CUE),
            services_notice: ChangeNotice::resume(NoticeTopic::Services),
        };
        // The notice wakes for a mount that moves after the member joined;
        // one already mounted, and a floor of `immediate` services already
        // settled, are looked at now.
        services.serve_mounts();
        services.settled(Duration64::from_nanos(tairix_rt::clock_get()));
        let session = Launch {
            path: config.session().path.as_bytes(),
            uid: config.session().uid,
        };
        match supervise(&mut services, &mut sessions, session) {
            Outcome::NoConsoles => EXIT_NO_CONSOLES,
            Outcome::WaitFailed => EXIT_WAIT_FAILED,
            Outcome::Exhausted => EXIT_SESSION_EXHAUSTED,
        }
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program's real
// entry — the freestanding `tairix-rt` `_start` path — is not compiled, so
// this inert `main` keeps the crate building under the host tooling. It
// parses the compiled-in default config (touching the parser's accessors and
// the `service_name` derivation each boot-floor entry now flows through) so a
// malformed `DEFAULT_CONFIG` is caught by an ordinary `cargo build`, and
// drives the session supervisor against scripted seams that replay one of
// every event, so no reactor arm is dead code on the host. It performs no
// I/O. The real engine-backed [`Services`](supervisor::Services) glue is
// exercised by the freestanding build and the QEMU boot vertical; the pure
// supervision policy and the engine itself are host-tested in their own
// modules.
/// A host-stub session seam replaying a scripted event sequence, so the host
/// build drives every arm of the reactor's dispatch.
#[cfg(not(freestanding))]
struct StubSessions {
    /// The events `wait_next` replays, in order; a spent script reports a
    /// failed park so the supervisor terminates.
    script: &'static [supervisor::Woke],
    next: usize,
}

#[cfg(not(freestanding))]
impl supervisor::Sessions for StubSessions {
    fn console_count(&mut self) -> i64 {
        1
    }
    fn spawn_at(&mut self, _path: &[u8], _console: u32, _uid: u32) -> i64 {
        1
    }
    fn wait_next(&mut self, _timeout_ns: u64, _status: &mut i32) -> supervisor::Woke {
        let woke = self
            .script
            .get(self.next)
            .copied()
            .unwrap_or(supervisor::Woke::Failed);
        self.next += 1;
        woke
    }
    fn report_launch_failure(&mut self, _path: &[u8], _console: u32, _err: i64) {}
    fn rest(&mut self, _ns: u64, _first: bool) {}
}

/// A host-stub service seam that records which reactor callbacks the
/// supervisor drove, so the host build covers the dispatch rather than only
/// type-checking it.
#[cfg(not(freestanding))]
#[derive(Default)]
struct StubServices {
    control: usize,
    enrol: usize,
    introspect: usize,
    activation: usize,
    notice: usize,
    deadlines: usize,
    cues: usize,
    mounts: usize,
    exits: usize,
}

#[cfg(not(freestanding))]
impl supervisor::Services for StubServices {
    fn on_child_exit(&mut self, _pid: u64, _exit_code: i32) {
        self.exits += 1;
    }
    fn any_running(&self) -> bool {
        false
    }
    fn next_timeout_ns(&mut self) -> u64 {
        tairix_abi::NO_TIMEOUT_NS
    }
    fn serve_control(&mut self) {
        self.control += 1;
    }
    fn serve_enrol(&mut self) {
        self.enrol += 1;
    }
    fn serve_introspect(&mut self) {
        self.introspect += 1;
    }
    fn serve_activation(&mut self) {
        self.activation += 1;
    }
    fn serve_notice(&mut self) {
        self.notice += 1;
    }
    fn expire_deadlines(&mut self) {
        self.deadlines += 1;
    }
    fn serve_cue(&mut self) {
        self.cues += 1;
    }
    fn serve_mounts(&mut self) {
        self.mounts += 1;
    }
}

#[cfg(not(freestanding))]
fn main() {
    if let Ok(config) = startup::StartupConfig::parse(startup::DEFAULT_CONFIG) {
        let mut banner_buf = [0u8; startup::BANNER_MAX];
        // Touch the derivations every startup entry flows through — the
        // floor and the enrolment-governed tier alike — so a regression in
        // them is caught by an ordinary host build.
        for entry in config
            .services()
            .iter()
            .chain(config.enrolled())
            .chain(config.ondemand())
        {
            let _ = (
                startup::service_name(entry.path),
                entry.readiness,
                entry.requires.iter().count(),
                entry.provides.is_empty(),
            );
        }
        let _ = (
            config.session(),
            config.enabled_by_image().count(),
            startup::render_banner(None, &mut banner_buf),
        );
    }
    // Drive the reactor's dispatch over a scripted seam so an ordinary host
    // build covers every arm: a control request, an enrolment request, a
    // client activation, a service's own readiness notice, a cue's answer, a
    // mount-table move, a lapsed deadline, a non-session child exit, a park
    // the machine was too short of memory for, then a failed park that ends
    // the loop.
    let mut services = StubServices::default();
    let mut sessions = StubSessions {
        script: &[
            supervisor::Woke::Control,
            supervisor::Woke::Enrol,
            supervisor::Woke::Introspect,
            supervisor::Woke::Activation,
            supervisor::Woke::Notice,
            supervisor::Woke::Cue,
            supervisor::Woke::Mounts,
            supervisor::Woke::Deadline,
            supervisor::Woke::Child(4242),
            supervisor::Woke::Short,
            supervisor::Woke::Failed,
        ],
        next: 0,
    };
    assert_eq!(
        supervisor::supervise(
            &mut services,
            &mut sessions,
            supervisor::Launch {
                path: b"session",
                uid: 0,
            },
        ),
        supervisor::Outcome::WaitFailed
    );
    assert_eq!(
        (
            services.control,
            services.enrol,
            services.introspect,
            services.activation,
            services.notice,
            services.cues,
            services.mounts,
            services.deadlines,
            services.exits
        ),
        (1, 1, 1, 1, 1, 1, 1, 1, 1)
    );
}
