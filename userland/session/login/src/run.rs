//! The `Run` entry-point binary of the login service, installed at
//! `/System/Services/login.app/Run` (`plans/PI.md` P11) — the
//! program PID 1 `init` launches as the per-console session supervisor.
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so
//! it links the Rust userland runtime `tairix-rt` — never the C ABI, which
//! exists solely for programs **not** written in Rust.
//! `tairix-rt` provides `_start`, the per-process stack canary, the panic handler, the `mem_map`-backed global allocator, and the
//! syscall wrappers; `tairix_rt::entry!` names this program's `main`.
//!
//! `main` wires the real seams the [`tairix_login::Login`] state machine
//! drives and supervises sessions on this console:
//!
//! * [`tairix_login::LoginView`] as the full-screen curses view
//!   ([`tairix_login::CursesView`]) over the **inherited standard
//!   streams**: rendered bytes go to fd 1, keystrokes come from fd 0. The
//!   view selects the raw (echo-off) discipline through the
//!   `stream_input_mode` syscall for the whole page — it echoes the
//!   username itself and renders nothing for the password — and refuses a
//!   password read outright if raw mode cannot be selected (never echo a
//!   credential). Its status bars query `sysinfod` (identity, memory,
//!   load/task/user censuses) and the kernel wall clock; a refused or
//!   unavailable figure renders as a placeholder and never blocks a login.
//! * [`tairix_login::UsersAuthenticator`] over the user database obtained
//!   through the capability-gated `users_db_read` syscall (`CAP_USERS_READ`) and re-parsed with the fail-closed `tairix-users`
//!   parser. When no database is held — an installer image, or the boot
//!   read refused the record — a deny-all authenticator is wired instead,
//!   so the prompt stays up and **every** login is refused (fail closed, never invent an account).
//! * [`tairix_login::SessionLauncher`] through the `spawn` syscall: the
//!   authenticated
//!   record's **shell of choice** is spawned and supervised; the session's
//!   exit code is reported back to the login loop.
//! * [`tairix_login::handle_elevate_request`] over this console's reserved
//!   elevation call endpoint (`plans/CAPABILITY_USE.md` CU5): while the
//!   session runs, the supervision wait multiplexes the shell child with the
//!   endpoint, so an `elevate <user> <program>` request from the session's
//!   shell is re-authenticated (same authenticator as the prompt,
//!   timing-equalised, refusals indistinguishable) and its command run as
//!   the target account while the shell blocks in its `ipc_call`. The same
//!   endpoint also answers a caller's own `Verify`-only request — no
//!   program runs, and the account checked is the caller's kernel-attested
//!   uid (read off the same `call_peer_origin` result as the console),
//!   never a name the request supplies — and starts the screen recorder for
//!   a `LaunchWired` one, in the requester's session, handing the requester
//!   its control pipes with `fd_grant`. Binding the reserved id requires
//!   login's `CAP_IPC_BIND_PRIVILEGED`; when no rendezvous can be bound the
//!   failure is audited and sessions simply run without a broker (requests
//!   fail closed at the missing endpoint).
//! * [`tairix_login::handle_session_request`] over the reserved `session-v1`
//!   endpoint (`plans/NEW-DESKTOP-LOGIN.md` G4), multiplexed on that same
//!   wait-set. A round that can be graphical starts the login screen as the
//!   unprivileged `greeter` service account, serves it until a verdict is
//!   accepted, then starts — or resumes — that account's desktop. A session
//!   that asks to step aside keeps its processes and its place in the
//!   session table while the login screen comes back up.
//! * [`tairix_login::Seat`] through `seat_give` and `seat_revoke`: this service
//!   alone says who may take the screen, giving it to each login screen, desktop
//!   and text login as it starts, and calls nobody to a screen the last holder
//!   has not left.
//!
//! Each completed session (or exhausted attempt budget) loops back to a
//! fresh `login:` prompt — login supervises this console's sessions. A dead
//! console (a failed read) exits instead, first telling every session still
//! on the table to end, since nothing could wake one once this process is
//! gone; PID 1 `init` supervises login itself and relaunches it
//! (`plans/SPAWN.md` SP6).
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
#[cfg(freestanding)]
mod program {
    // The session-launch path builds the child environment with the heap,
    // which is live by then (a successful authentication already parsed the
    // user database). `tairix-rt` registers the process global allocator.
    extern crate alloc;

    use alloc::string::String;
    use alloc::vec::Vec;

    use core::cell::{Cell, RefCell};
    use core::time::Duration;
    use tairix_abi::display_ipc::{DisplayRequest, DISPLAY_ENDPOINT, DISPLAY_MODE_REPLY_LEN};
    use tairix_abi::driver_store::SystemConfigFile;
    use tairix_abi::elevate::{
        elevate_endpoint, ElevateArgv, WiredLaunch, ELEVATE_MAX_OUTPUT, ELEVATE_MAX_REPLY,
        ELEVATE_MAX_REQUEST,
    };
    use tairix_abi::notice::{Notice, NoticeTopic};
    use tairix_abi::seat::SEAT_PRIMARY;
    use tairix_abi::secret::Secret;
    use tairix_abi::session_ipc::{
        SessionWake, SESSION_ENDPOINT, SESSION_END_GRACE, SESSION_MAX_REPLY, SESSION_MAX_REQUEST,
        SESSION_WAKE_LEN, SESSION_WHEN_CALLED,
    };
    use tairix_abi::sysinfo::{KernelMemoryStats, LoadAverage, SysinfoQueryId, SystemIdentity};
    use tairix_abi::time::Duration64;
    use tairix_abi::{
        AppIdentity, Errno, FdWire, InputMode, OpenFlags, ProcId, Reap, Signal, SpawnAttach,
        Time64, WaitSetOp, WaitSourceKind, ORIGIN_CONSOLE_NONE,
    };
    use tairix_caps::CapabilitySet;
    use tairix_curses::{Screen, Size, StreamTty};
    use tairix_login::elevate::ElevateLauncher;

    use tairix_abi::font_ipc::FONT_SERVICE_NAME;
    use tairix_abi::{DESKTOP_RUN_PATH, GRAPHICAL_LOGIN_PROGRAMS, GREETER_RUN_PATH};
    use tairix_log::{log, Event, EventId, Field, FieldValue, Level};
    use tairix_login::{
        audit_launch_ended_abnormally, audit_wired_ended, await_display, configured_session_kind,
        drain_bounded, effective_session_kind, elevated_attach, end_live_sessions, end_session,
        events, forget_ended_sessions, handle_elevate_request, handle_session_request,
        home_refusal, presenter_attach, seat, session_environment, session_program, supervise,
        text_session_attach, Ahead, AttemptBudget, AuthenticatedUser, Authenticator, Authority,
        Call, Caller, Captured, ConfigStore, ConsoleMode, Credentials, CursesView, DbAccounts,
        DbLoad, ElevateDirectory, GuessMeter, HashOffer, InputWait, InputWake, LiveSessions, Login,
        LoginConfig, LoginError, LoginStatus, LoginView, ProgramRequests, Seat, SessionDirectory,
        SessionEnd, SessionKind, SessionLauncher, SessionOutcome, SessionWaker, StatusSource,
        Wired, ZoneStoreGrant, SESSION_FALLBACK_DIRECTORY,
    };
    use tairix_procinfo::{call, IpcTransport};
    use tairix_rt::io::write_stderr_line;
    use tairix_rt::services::{connect, disconnect};
    use tairix_rt::LogSink;
    use tairix_soundtheme::cue::RtCuePost;
    use tairix_soundtheme::{Answer, PostedCues, SoundEvent, CUE_ANSWER_DEADLINE_NS};
    use tairix_termcap::TermType;
    use tairix_users::{UsersDb, GREETER_UID, MAX_DB_LEN};
    use tairix_util::secret::wipe;

    /// Authentication attempts per login round before the round fails
    /// closed and the loop opens a fresh one. The
    /// bound exists so a wedged automation cannot hold one round open
    /// forever; the supervising loop itself is the retry path.
    const MAX_ATTEMPTS: u32 = 3;

    /// Bound on a single `users_db_wait` park while the database is
    /// [`DbLoad::Pending`] (the root is still being mounted).
    ///
    /// The kernel wakes the wait the instant the unlock reaches a terminal
    /// outcome, so this is only a safety net: should a wake ever be missed,
    /// the wait returns `TimedOut` and [`supervise()`] re-reads and re-parks
    /// rather than blocking forever. Five seconds is far longer than an
    /// unlock takes yet short enough to recover promptly; the wait parks the
    /// CPU throughout, so a long bound costs nothing.
    const DB_WAIT_TIMEOUT_NS: u64 = 5_000_000_000;

    /// The console line discipline behind the view: the `stream_input_mode`
    /// syscall. Raw (echo off, per-keystroke) while the view owns the
    /// screen; cooked restored for the launched session. A failed raw
    /// toggle reports `false`, and the view then refuses to read a password
    /// that would echo (fail closed).
    struct RtConsoleMode;

    impl ConsoleMode for RtConsoleMode {
        fn raw(&self) -> bool {
            tairix_rt::set_input_mode(InputMode::Raw) >= 0
        }

        fn cooked(&self) {
            let _ = tairix_rt::set_input_mode(InputMode::Cooked);
        }

        fn purge(&self) {
            // The kernel discards the retained screens, the pending input,
            // and the discipline together; a refusal leaves the terminal as
            // it was and the login still re-prompts.
            let _ = tairix_rt::purge_terminal();
        }
    }

    /// The text prompt's wait-set token for console input.
    const PROMPT_INPUT: u64 = 1;
    /// The text prompt's wait-set token for a notice a round's choice of
    /// login rests on.
    const PROMPT_MOVED: u64 = 2;

    /// Where the text prompt waits: one wait-set over the console's input and
    /// the notices a round's choice of login rests on — a display service
    /// arriving or its output moving, and the volumes holding the bundles and
    /// the settings store. Its own set, so the requests login serves elsewhere
    /// never wake the prompt.
    struct RtInputWait {
        /// `None` when the console could not be watched: every wait then
        /// reports input at once, and the view's own bounded read waits.
        set: Option<u64>,
        /// A notice moved while the prompt could not give way, to be weighed
        /// at the next wait that can rather than lost.
        moved: Cell<bool>,
    }

    impl RtInputWait {
        /// Build the wait-set, recording — and leaving the prompt unwatched —
        /// when any member is refused.
        fn new(sink: LogSink) -> Self {
            let set = Self::watch()
                .map_err(|errno| {
                    log(
                        &sink,
                        &Event {
                            level: Level::Warn,
                            id: events::TEXT_ROUND_UNWATCHED,
                            message: "login: the text prompt cannot watch for a graphical login",
                            fields: &[Field {
                                key: "error",
                                value: FieldValue::Error(errno),
                            }],
                        },
                    );
                })
                .ok();
            Self {
                set,
                moved: Cell::new(false),
            }
        }

        fn watch() -> Result<u64, Errno> {
            let set = Errno::syscall_result(tairix_rt::waitset_create())?;
            let members = [
                (
                    WaitSourceKind::Stream,
                    u64::from(tairix_abi::STDIN),
                    PROMPT_INPUT,
                ),
                (
                    WaitSourceKind::SystemNotice,
                    u64::from(NoticeTopic::DisplayOutput.as_u32()),
                    PROMPT_MOVED,
                ),
                (
                    WaitSourceKind::SystemNotice,
                    u64::from(NoticeTopic::Mounts.as_u32()),
                    PROMPT_MOVED,
                ),
            ];
            for (kind, id, token) in members {
                let ret = tairix_rt::waitset_ctl(set, WaitSetOp::Add, kind, id, token);
                if ret != 0 {
                    return Err(Errno::from_syscall(ret));
                }
            }
            Ok(set)
        }
    }

    impl InputWait for RtInputWait {
        fn wait(&self, bound: Duration, may_yield: bool) -> InputWake {
            let Some(set) = self.set else {
                return InputWake::Input;
            };
            if may_yield && self.moved.take() && graphical_login_now() {
                return InputWake::Superseded;
            }
            let bound_ns = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX).max(1);
            let deadline = tairix_rt::clock_get().saturating_add(bound_ns);
            loop {
                let left = deadline.saturating_sub(tairix_rt::clock_get());
                if left == 0 {
                    return InputWake::Elapsed;
                }
                let token = match tairix_rt::waitset_wait(set, left) {
                    Ok(Some(token)) => token,
                    Ok(None) => return InputWake::Elapsed,
                    // Any other answer hands the wait to the view's own read,
                    // which fails closed on a dead console.
                    Err(_) => return InputWake::Input,
                };
                if token == PROMPT_INPUT {
                    return InputWake::Input;
                }
                if !may_yield {
                    self.moved.set(true);
                } else if graphical_login_now() {
                    return InputWake::Superseded;
                }
            }
        }
    }

    /// Whether a display service is all a graphical login is short of.
    fn display_awaited() -> bool {
        matches!(graphical_availability(), Graphical::NoDisplay(_))
            && session_default() == SessionKind::Graphical
    }

    /// Whether a round starting now would run the graphical login.
    fn graphical_login_now() -> bool {
        graphical_availability() == Graphical::Available
            && session_default() == SessionKind::Graphical
    }

    /// The view's status figures, queried live from `sysinfod` and the
    /// kernel wall clock. Every figure is best-effort: a refused or failed
    /// query leaves its field `None` and the view renders a placeholder —
    /// a denied optional query never blocks a login.
    struct RtStatusSource;

    impl RtStatusSource {
        /// One payload-free query, `None` on any refusal or failure.
        fn query(query: SysinfoQueryId) -> Option<Vec<u8>> {
            call(&IpcTransport, query, &[]).ok()
        }
    }

    impl StatusSource for RtStatusSource {
        fn status(&self) -> LoginStatus {
            let mut status = LoginStatus::default();
            if let Some(identity) = Self::query(SysinfoQueryId::SYSTEM_IDENTITY)
                .and_then(|bytes| SystemIdentity::from_bytes(&bytes).ok())
            {
                // An unprovisioned machine has an empty hostname; the view
                // shows the honest placeholder rather than an invented name.
                if let Ok(name) = core::str::from_utf8(identity.hostname_bytes()) {
                    if !name.is_empty() {
                        status.hostname = Some(String::from(name));
                    }
                }
                status.version = Some(identity.version());
            }
            if let Some(memory) = Self::query(SysinfoQueryId::KERNEL_MEMORY_STATS)
                .and_then(|bytes| KernelMemoryStats::from_bytes(&bytes).ok())
            {
                status.memory = Some((
                    memory.total_bytes.saturating_sub(memory.free_bytes),
                    memory.total_bytes,
                ));
            }
            if let Some(load) = Self::query(SysinfoQueryId::LOAD_AVERAGE)
                .and_then(|bytes| LoadAverage::from_bytes(&bytes).ok())
            {
                status.load = Some([load.load1, load.load5, load.load15]);
                status.tasks = Some(load.total_tasks);
                status.users = Some(load.users);
            }
            status
        }

        fn now(&self) -> Option<Time64> {
            let reading = tairix_rt::wall_time().ok()?;
            reading.state().is_set().then(|| reading.time())
        }

        fn monotonic_ns(&self) -> u64 {
            tairix_rt::clock_get()
        }
    }

    /// The waitset token naming this console's elevation call endpoint.
    const TOKEN_ELEVATE: u64 = 1;

    /// Calls one caller may hold at either broker endpoint: one exchange at a
    /// time, and another caller's request waits its turn rather than being
    /// refused or crowding this one out.
    const CALLER_DEPTH: usize = 1;
    /// The waitset token naming the running child: the session, or the
    /// login screen while a graphical round is up.
    const TOKEN_CHILD: u64 = 2;
    /// The waitset token naming the `session-v1` endpoint the graphical
    /// login screen calls.
    const TOKEN_SESSION: u64 = 3;
    /// The waitset token naming every child a non-blocking elevated launch
    /// started. Shared by all of them: the wake says only "one of mine
    /// exited", and the sweep that follows finds which.
    const TOKEN_LAUNCHED: u64 = 4;
    /// The waitset token naming the sound authority's answer to a cue.
    const TOKEN_CUE: u64 = 5;

    /// Consecutive greeters a graphical round starts before it gives up and
    /// runs the text login instead.
    ///
    /// A login screen that cannot reach an accepted verdict — it will not
    /// start, it dies, it is dismissed — must never leave the machine
    /// impossible to log in to, so the round degrades after three tries
    /// rather than restarting for ever.
    const GREETER_ATTEMPTS: u32 = 3;

    /// Bound on one wait-set park while supervising a child the set could
    /// **not** be made to watch.
    ///
    /// Normally the child is a member of the set and its exit wakes an
    /// unbounded park, so nothing periodic runs. This is the fallback for
    /// the one case with no wake source at all — a child the kernel refused
    /// to add, including one that had already gone before the add — where a
    /// bounded park plus a non-blocking reap is the only way to notice its
    /// exit. The CPU sleeps in between; nothing spins.
    const UNWATCHED_CHILD_POLL_NS: u64 = 5_000_000_000;

    /// Whether supervision of a child carries on after a served request.
    enum Watch {
        /// Keep parking until the child exits.
        Keep,
        /// Stop supervising, leaving the child running: the desktop session
        /// gave up the screen and is now a background one.
        Release,
    }

    /// How supervising a child ended.
    enum Watched {
        /// It exited, with this code.
        Exited(i32),
        /// It runs on, released by [`Watch::Release`], and keeps its place in
        /// the session table.
        Released,
    }

    /// This console's bound rendezvous — the elevation endpoint a running
    /// session's shell posts to, and the reserved `session-v1` endpoint the
    /// graphical login screen calls — plus the one wait-set that
    /// multiplexes both with the running child.
    ///
    /// Bound **once** at startup ([`ConsoleServer::bind`]): a call endpoint
    /// lives until its owning task exits (there is no destroy syscall,
    /// exactly as `sysinfod`/`journald` hold theirs), and the one wait-set
    /// is reused across rounds — only the per-round child member is added
    /// and removed — so supervision allocates no kernel object per round.
    ///
    /// The two endpoints are independently optional: a refused bind takes
    /// away only its own facility, audited, and never the other.
    struct ConsoleServer {
        /// The reusable wait-set holding both endpoint members.
        waitset: u64,
        /// Login's own kernel-attested console index: the placement every
        /// requester's attested console is checked against.
        own_console: u64,
        /// The bundle login itself runs, whose publisher the desktop session
        /// must share to be told who may allow a program.
        own_app: Option<AppIdentity>,
        /// This console's `elevate_endpoint` id, when it could be bound.
        elevate: Option<u64>,
        /// The reserved `session-v1` endpoint, when it could be bound.
        session: Option<u64>,
        /// Children started by a non-blocking or wired elevated launch and
        /// not yet reaped.
        ///
        /// Their requester cannot wait on them (they are login's children,
        /// not its), so login owns collecting them. Each is joined to the
        /// wait-set under [`TOKEN_LAUNCHED`], so an exit wakes whichever
        /// supervision is parked and the sweep reaps it.
        launched: RefCell<Vec<Launched>>,
        /// The login and logout sounds asked for and not yet answered, whose
        /// answers wake the set under [`TOKEN_CUE`].
        cues: RefCell<PostedCues>,
    }

    impl ConsoleServer {
        /// Bind this console's rendezvous from login's **own** attested
        /// origin, wiring the reusable wait-set.
        ///
        /// `None` means neither facility can be served: a process with no
        /// console-backed streams has no rendezvous to serve, and no
        /// wait-set means nothing to multiplex on. A bind refusal for one
        /// endpoint (its id squatted ahead of us, no registry) leaves that
        /// one `None` and must never be "recovered" by serving elsewhere;
        /// the caller audits each absence.
        fn bind() -> Option<Self> {
            let own = tairix_rt::self_origin().ok()?;
            let own_console = own.console();
            if own_console == ORIGIN_CONSOLE_NONE {
                return None;
            }
            let waitset = tairix_rt::waitset_create();
            if waitset < 0 {
                return None;
            }
            #[allow(clippy::cast_sign_loss)] // `waitset >= 0` is the handle encoding.
            let waitset = waitset as u64;
            let mut server = Self {
                waitset,
                own_console,
                own_app: own.app().copied(),
                elevate: None,
                session: None,
                launched: RefCell::new(Vec::new()),
                cues: RefCell::new(PostedCues::new()),
            };
            // Unrestricted senders on both: any process may post —
            // placement and identity are enforced per request by the
            // brokers, which answer each request in the turn that receives
            // it, so an exchange is serialised by design and a caller holds
            // one at a time.
            server.elevate = elevate_endpoint(own_console).ok().filter(|endpoint| {
                server.bind_endpoint(
                    *endpoint,
                    ELEVATE_MAX_REQUEST,
                    ELEVATE_MAX_REPLY,
                    TOKEN_ELEVATE,
                )
            });
            if server.bind_endpoint(
                SESSION_ENDPOINT,
                SESSION_MAX_REQUEST,
                SESSION_MAX_REPLY,
                TOKEN_SESSION,
            ) {
                server.session = Some(SESSION_ENDPOINT);
            }
            Some(server)
        }

        /// Create one call endpoint and join it to the wait-set under
        /// `token`, reporting whether both steps succeeded.
        fn bind_endpoint(
            &self,
            endpoint: u64,
            max_request: usize,
            max_reply: usize,
            token: u64,
        ) -> bool {
            let empty = CapabilitySet::empty();
            if tairix_rt::call_create(
                endpoint,
                &empty,
                &empty,
                max_request,
                max_reply,
                CALLER_DEPTH,
            ) != 0
            {
                return false;
            }
            tairix_rt::waitset_ctl(
                self.waitset,
                WaitSetOp::Add,
                WaitSourceKind::Endpoint,
                endpoint,
                token,
            ) == 0
        }

        /// Receive, decide, and answer one posted elevation request.
        ///
        /// The receive is non-blocking: this wait-set also supervises the
        /// session's shell child, and the queued request the wake reported
        /// may have been cancelled (its poster exited), so parking here
        /// would wedge session supervision on an endpoint with nothing to
        /// serve. An empty queue simply returns.
        ///
        /// The request buffer carries an offered password, so it is zeroed
        /// before this returns on every path. A recv failure is dropped
        /// (the poster's `ipc_call` observes its error); a reply failure is
        /// dropped likewise — the decision and its audit record already
        /// stand — save that a child started wired to the requester is ended,
        /// since nothing else could ever reach it.
        fn serve_elevate(
            &self,
            endpoint: u64,
            broker: &Broker<'_>,
            directory: &dyn ElevateDirectory,
        ) {
            let mut request = [0u8; ELEVATE_MAX_REQUEST];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(endpoint, &mut request, &mut ticket) else {
                wipe(&mut request);
                return;
            };
            let peer = attest(endpoint, ticket);
            // The scratch a captured run's output, or an account page, is
            // written into.
            let mut output = [0u8; ELEVATE_MAX_OUTPUT];
            let launcher = RtElevateLauncher {
                server: self,
                requester: peer.instance,
                wired: Cell::new(None),
            };
            let reply = handle_elevate_request(
                &request[..len],
                &Caller {
                    console: peer.console,
                    uid: peer.uid,
                    app: peer.app.as_ref(),
                },
                &Authority {
                    console: self.own_console,
                    app: self.own_app.as_ref(),
                    authenticator: broker.authenticator,
                    launcher: &launcher,
                    programs: &RtProgramRequests,
                    directory,
                    sink: &broker.sink,
                },
                &mut broker.meter.borrow_mut(),
                monotonic_now(),
                &mut output,
            );
            wipe(&mut request);
            let mut reply_buf = [0u8; ELEVATE_MAX_REPLY];
            let delivered = reply.encode(&mut reply_buf).is_ok_and(|total| {
                tairix_rt::call_reply(endpoint, ticket, &reply_buf[..total]) == 0
            });
            // A recorder whose pipes the requester never heard of would run on
            // where nothing can reach it: it is ended, and reaped as any is.
            if let (false, Some(pid)) = (delivered, launcher.wired.get()) {
                let _ = tairix_rt::signal(pid, Signal::Kill);
            }
        }

        /// Receive, decide, and answer one posted `session-v1` request from
        /// the graphical login screen.
        ///
        /// Non-blocking for the same reason the elevation receive is: this
        /// wait-set also supervises a child, so a wake whose queued call was
        /// cancelled must not park the loop.
        ///
        /// The request buffer carries an offered password, so it is zeroed
        /// before this returns on every path.
        ///
        /// Reports [`Watch::Release`] when the request was the presenting
        /// session giving up the screen, so the caller stops supervising it
        /// and puts the login screen back up.
        fn serve_session(
            &self,
            endpoint: u64,
            directory: &mut dyn SessionDirectory,
            authenticator: &dyn Authenticator,
            broker: &Broker<'_>,
        ) -> Watch {
            let mut request = [0u8; SESSION_MAX_REQUEST];
            let mut ticket = 0u64;
            let Ok(len) = tairix_rt::call_recv_nonblock(endpoint, &mut request, &mut ticket) else {
                wipe(&mut request);
                return Watch::Keep;
            };
            let peer = attest(endpoint, ticket);
            let mut reply = [0u8; SESSION_MAX_REPLY];
            let answer = handle_session_request(
                &request[..len],
                peer.uid,
                peer.console,
                self.own_console,
                directory,
                authenticator,
                &RtZoneGrant { to: peer.instance },
                &mut broker.meter.borrow_mut(),
                monotonic_now(),
                &broker.sink,
                &mut reply,
            );
            wipe(&mut request);
            let delivered = answer.len > 0
                && tairix_rt::call_reply(endpoint, ticket, &reply[..answer.len]) == 0;
            // Supervision is handed back only once the session has its
            // verdict: a session that never heard "accepted" still holds the
            // seat, so releasing it would leave the login screen unable to
            // take the screen it was told was free.
            if answer.stepped_aside && delivered {
                Watch::Release
            } else {
                Watch::Keep
            }
        }

        /// Answer any request already queued on `endpoint` and discard it,
        /// so a round never inherits one posted while it was not listening.
        ///
        /// Both endpoints hold a single queued call, so one uncollected
        /// request from an unauthorised poster would otherwise block the
        /// next legitimate caller's post — an availability defect, not just
        /// a stale message.
        fn drain_session(
            &self,
            directory: &mut dyn SessionDirectory,
            authenticator: &dyn Authenticator,
            broker: &Broker<'_>,
        ) {
            if let Some(endpoint) = self.session {
                // No child is under supervision here, so a step-aside
                // verdict has nothing to hand back to.
                let _ = self.serve_session(endpoint, directory, authenticator, broker);
            }
        }

        /// Record a child a non-blocking or wired elevated launch just
        /// started, so login collects it when it exits.
        ///
        /// Joining it to the wait-set makes its exit a wake source of the
        /// same supervision that is already parked, so the sweep costs a
        /// wake rather than a poll. A child the kernel refuses to add is
        /// still tracked: the sweep also runs whenever supervision starts,
        /// so it is collected then instead of never.
        fn track_launched(&self, child: Launched) {
            let _ = tairix_rt::waitset_ctl(
                self.waitset,
                WaitSetOp::Add,
                WaitSourceKind::Child,
                child.pid.unsigned_abs(),
                TOKEN_LAUNCHED,
            );
            self.launched.borrow_mut().push(child);
        }

        /// Reap every tracked launch that has already exited, dropping its
        /// wait-set member with it so the reusable set never carries a
        /// stale PID.
        ///
        /// Non-blocking throughout: one that is still running keeps its
        /// place and is collected on a later wake.
        fn reap_launched(&self) {
            // `LogSink` carries no state, so the sweep names one here rather
            // than threading a zero-sized parameter through every caller.
            let sink = LogSink;
            let mut launched = self.launched.borrow_mut();
            launched.retain(|child| {
                if !launch_collected(*child, sink) {
                    return true;
                }
                let _ = tairix_rt::waitset_ctl(
                    self.waitset,
                    WaitSetOp::Del,
                    WaitSourceKind::Child,
                    child.pid.unsigned_abs(),
                    TOKEN_LAUNCHED,
                );
                false
            });
        }

        /// Ask for a session's start or end sound, never waiting for it: a
        /// refusal is the authority's to record, and the session goes on
        /// either way.
        fn cue(&self, event: SoundEvent) {
            let _ = self.cues.borrow_mut().post(
                &mut RtCuePost::new(self.waitset, TOKEN_CUE),
                event,
                Answer::Started,
                CUE_ANSWER_DEADLINE_NS,
            );
        }

        /// Park on the wait-set until `pid` exits, handing every other wake
        /// to `serve`, and report how the watch ended.
        ///
        /// The child is joined to the set so its exit wakes the park
        /// directly and the park is unbounded. Only a child the kernel
        /// refused to add has no wake source, and that park is bounded
        /// instead, each expiry re-checking with a non-blocking reap.
        /// Nothing here spins: every iteration either parks or has just
        /// served a request.
        ///
        /// A `serve` that answers [`Watch::Release`] ends the watch with the
        /// child still running — a desktop session that stepped aside — so
        /// the caller must neither reap it nor forget it.
        ///
        /// A wake naming a child an elevated launch started is collected
        /// here rather than handed to `serve`: reaping login's own children
        /// is login's business on every watch, not each caller's.
        fn supervise_child<F>(&self, pid: i64, mut serve: F) -> Result<Watched, Errno>
        where
            F: FnMut(u64) -> Watch,
        {
            // A launch whose exit landed between watches has no pending
            // wake left to deliver it, so start by collecting.
            self.reap_launched();
            let child_id = pid.unsigned_abs();
            let observed = tairix_rt::waitset_ctl(
                self.waitset,
                WaitSetOp::Add,
                WaitSourceKind::Child,
                child_id,
                TOKEN_CHILD,
            ) == 0;
            let timeout = if observed {
                u64::MAX
            } else {
                UNWATCHED_CHILD_POLL_NS
            };
            let status = loop {
                match tairix_rt::waitset_wait(self.waitset, timeout) {
                    // An unexpected wait failure must not wedge the round:
                    // reap directly rather than loop on a broken wait.
                    Ok(Some(TOKEN_CHILD)) | Err(_) => break plain_wait(pid).map(Watched::Exited),
                    Ok(Some(TOKEN_LAUNCHED)) => self.reap_launched(),
                    Ok(Some(TOKEN_CUE)) => {
                        self.cues
                            .borrow_mut()
                            .collect(&mut RtCuePost::new(self.waitset, TOKEN_CUE), |_, _| {});
                    }
                    Ok(Some(token)) => {
                        if matches!(serve(token), Watch::Release) {
                            break Ok(Watched::Released);
                        }
                    }
                    Ok(None) => {}
                }
                if let Some(status) = reap_if_exited(pid) {
                    break Ok(Watched::Exited(status));
                }
            };
            // Drop the child's member so the reusable set never carries a
            // stale PID into the next round, whether it was reaped or
            // released still running.
            if observed {
                let _ = tairix_rt::waitset_ctl(
                    self.waitset,
                    WaitSetOp::Del,
                    WaitSourceKind::Child,
                    child_id,
                    TOKEN_CHILD,
                );
            }
            status
        }
    }

    /// One received call's kernel-attested caller, read from the per-call
    /// origin the kernel records — never from the message.
    struct Peer {
        console: u64,
        uid: Option<u32>,
        instance: ProcId,
        app: Option<AppIdentity>,
    }

    /// Attest the caller of `ticket`.
    ///
    /// A failed read fails closed to "no console", "no attested uid", no
    /// instance and no bundle, which every broker refuses, rather than a
    /// guessed or defaulted real identity.
    fn attest(endpoint: u64, ticket: u64) -> Peer {
        tairix_rt::peer_origin(endpoint, ticket).map_or(
            Peer {
                console: ORIGIN_CONSOLE_NONE,
                uid: None,
                instance: ProcId::KERNEL,
                app: None,
            },
            |origin| Peer {
                console: origin.console(),
                uid: Some(origin.uid()),
                instance: origin.proc_id(),
                app: origin.app().copied(),
            },
        )
    }

    /// Reads a program's manifest under login's own identity, bounded by the
    /// manifest ceiling, and answers what it requests as the load gate reads
    /// it.
    struct RtProgramRequests;

    impl ProgramRequests for RtProgramRequests {
        fn requested(&self, program: &str) -> Result<CapabilitySet, Errno> {
            let bundle = tairix_appstore::bundle_of_entry(program).ok_or(Errno::NotFound)?;
            let manifest = tairix_rt::read_path_to_end(
                tairix_appstore::manifest_path(bundle).as_bytes(),
                tairix_abi::APPINFO_WIRE_MAX,
            )
            .map_err(Errno::from_syscall)?;
            let header = tairix_appstore::decode_manifest(&manifest).ok_or(Errno::OutOfRange)?;
            tairix_appload::requested_capabilities(&manifest, &header)
                .map_err(tairix_appload::RequestRefused::errno)
        }
    }

    /// Delegates the zone store to the caller `to` from a descriptor opened
    /// for the delegation and closed at once: the delegation names the path
    /// and re-opens it under this process's identity.
    struct RtZoneGrant {
        to: ProcId,
    }

    impl ZoneStoreGrant for RtZoneGrant {
        fn grant(&self) -> Result<core::num::NonZeroU64, Errno> {
            let file = tairix_rt::File::open(
                tairix_tz::STORE_PATH.as_bytes(),
                tairix_abi::fs::OpenFlags::READ,
            )
            .map_err(Errno::from_syscall)?;
            let handle = Errno::syscall_result(tairix_rt::fd_grant(file.fd(), 0, self.to, 0))?;
            // The kernel mints handles from one: zero is no delegation.
            core::num::NonZeroU64::new(handle).ok_or(Errno::OutOfRange)
        }
    }

    /// Posts the authority's wake messages through the `ipc_send` syscall.
    ///
    /// The one delivery path for both messages a session can receive: the
    /// resume that brings it back to the screen, and the end the authority
    /// sends on its way out.
    struct RtWaker;

    impl SessionWaker for RtWaker {
        fn wake(&self, mailbox: u64, message: SessionWake) -> bool {
            let mut buf = [0u8; SESSION_WAKE_LEN];
            let Ok(len) = message.encode(&mut buf) else {
                return false;
            };
            tairix_rt::ipc_send(mailbox, &buf[..len]).is_ok()
        }
    }

    /// The monotonic reading the attempt budget meters against.
    ///
    /// The kernel monotonic clock, never the wall clock, so a cooldown
    /// cannot be shortened by moving the time of day. Its epoch is
    /// unspecified and only differences matter, which is exactly what the
    /// budget compares.
    fn monotonic_now() -> Duration64 {
        Duration64::from_nanos(tairix_rt::clock_get())
    }

    /// The targeted blocking reap of a child login started.
    fn plain_wait(pid: i64) -> Result<i32, Errno> {
        let mut status = 0i32;
        let wret = tairix_rt::wait_exit(pid, &mut status);
        if wret < 0 {
            return Err(Errno::from_syscall(wret));
        }
        Ok(status)
    }

    /// A child an elevated launch started, which login reaps.
    #[derive(Copy, Clone)]
    struct Launched {
        pid: i64,
        /// Whether it was started wired to its requester: then its end is
        /// recorded however it came, closing the run an administrator allowed.
        wired: bool,
    }

    /// Whether `child` needs tracking no longer: it was reaped, or it is no
    /// longer login's child to reap at all. Keeping an untrackable entry
    /// would re-wake supervision for ever.
    ///
    /// A collected exit is audited on the way through: this reap is the only
    /// place login learns how one of these children ended, and their `stderr`
    /// is login's own console — invisible behind a desktop — or, for a wired
    /// one, closed, so nothing else can state the reason. A plain launch's
    /// clean end records nothing. One that is no longer login's child has no
    /// status to state.
    fn launch_collected(child: Launched, sink: LogSink) -> bool {
        match tairix_rt::try_reap(child.pid) {
            Reap::Exited(status) if child.wired => {
                audit_wired_ended(&sink, child.pid, status);
                true
            }
            Reap::Exited(status) => {
                audit_launch_ended_abnormally(&sink, child.pid, status);
                true
            }
            Reap::Gone => true,
            Reap::Running => false,
        }
    }

    /// Reap `pid` and report its exit code if it has already exited, without
    /// blocking. `None` means it is still running (or is not ours to reap).
    fn reap_if_exited(pid: i64) -> Option<i32> {
        match tairix_rt::try_reap(pid) {
            Reap::Exited(code) => Some(code),
            Reap::Running | Reap::Gone => None,
        }
    }

    /// `TZ=` the machine's own zone (`time.zone`), or `None` where it is the
    /// default or the machine configuration is refused — the login screen
    /// then reads the zone store's default.
    fn machine_zone_variable() -> Option<String> {
        let mut buf = [0u8; tairix_sysconfig::MAX_CONFIG_LEN + 1];
        let text = core::str::from_utf8(read_config_document(&mut buf).ok()?).ok()?;
        let zone = tairix_sysconfig::SystemConfig::parse(text)
            .ok()?
            .time_zone?;
        Some(alloc::format!("TZ={}", zone.as_str()))
    }

    /// The boot seat, given on and taken back through the kernel, with a
    /// wait-set of its own over its lease.
    struct RtSeat {
        /// `None` when the lease could not be watched.
        lease: Option<u64>,
    }

    impl RtSeat {
        /// Watch the seat's lease, which only the process serving the session
        /// rendezvous may.
        fn watch() -> Self {
            let lease = Errno::syscall_result(tairix_rt::waitset_create())
                .ok()
                .filter(|&set| {
                    tairix_rt::waitset_ctl(
                        set,
                        WaitSetOp::Add,
                        WaitSourceKind::SystemNotice,
                        u64::from(NoticeTopic::DisplayLease.as_u32()),
                        0,
                    ) == 0
                });
            Self { lease }
        }
    }

    impl Seat for RtSeat {
        fn give(&self, pid: Option<i64>) -> Result<(), Errno> {
            Errno::syscall_result(tairix_rt::seat_give(SEAT_PRIMARY, pid.unwrap_or(0))).map(drop)
        }

        fn held(&self) -> Result<bool, Errno> {
            match tairix_rt::notice(NoticeTopic::DisplayLease)? {
                Notice::DisplayLease(lease) => Ok(lease.live_generation().is_some()),
                _ => Err(Errno::OutOfRange),
            }
        }

        fn wait(&self, bound_ns: u64) -> Result<(), Errno> {
            let set = self.lease.ok_or(Errno::NotFound)?;
            tairix_rt::waitset_wait(set, bound_ns).map(drop)
        }

        fn take_back(&self) -> Result<(), Errno> {
            Errno::syscall_result(tairix_rt::seat_revoke(SEAT_PRIMARY)).map(drop)
        }

        fn now_ns(&self) -> u64 {
            tairix_rt::clock_get()
        }
    }

    /// Start `user`'s session program for `kind` as that user under `attach`,
    /// returning its PID.
    ///
    /// The one spawn both the text round and the graphical round use, so the
    /// environment they hand a session and the credential it starts under
    /// cannot diverge.
    ///
    /// The program starts in the account's home, or at
    /// [`SESSION_FALLBACK_DIRECTORY`] when the home is refused, with the
    /// session environment naming where it started, in a session of its own
    /// that ends everything it starts when it ends. The environment is data
    /// and grants no authority. Privilege switches user only at process creation, never
    /// by a running process mutating its own identity, and the kernel
    /// resolves the full credential from the authoritative identity table —
    /// login chooses *which* user but never fabricates the identity. A shell
    /// stays on login's own console; a desktop waits to be called to the screen.
    fn spawn_session(
        user: &AuthenticatedUser,
        kind: SessionKind,
        attach: &SpawnAttach,
        broker: &Broker<'_>,
    ) -> Result<i64, Errno> {
        let program = session_program(user, kind).as_bytes();
        let when_called = [program, SESSION_WHEN_CALLED.as_bytes()];
        let args = match kind {
            SessionKind::Graphical => &when_called[..],
            SessionKind::Text => &[],
        };
        // The home is entered as the account, which may search it where login
        // may not. A session refused it starts at the root instead; the
        // refusal is stated only once that start succeeds, since only then is
        // the home known to be what was refused.
        let refused = match start_session((program, args), attach, user, &user.home) {
            Err(errno) if home_refusal(errno) => errno,
            started => return started,
        };
        let pid = start_session((program, args), attach, user, SESSION_FALLBACK_DIRECTORY)?;
        let reason = alloc::format!("{refused}");
        write_stderr_line(format_args!(
            "login: cannot enter {}: {reason}; the session starts in {SESSION_FALLBACK_DIRECTORY}",
            user.home
        ));
        log(
            &broker.sink,
            &Event {
                level: Level::Warn,
                id: events::SESSION_HOME_REFUSED,
                message: "home could not be entered; the session starts at the root",
                fields: &[
                    Field {
                        key: "user",
                        value: FieldValue::Str(&user.username),
                    },
                    Field {
                        key: "home",
                        value: FieldValue::Str(&user.home),
                    },
                    Field {
                        key: "reason",
                        value: FieldValue::Str(&reason),
                    },
                ],
            },
        );
        Ok(pid)
    }

    fn start_session(
        (program, args): (&[u8], &[&[u8]]),
        attach: &SpawnAttach,
        user: &AuthenticatedUser,
        directory: &str,
    ) -> Result<i64, Errno> {
        // Allocating here is safe: a successful authentication already
        // parsed the database, so the heap is live well before this launch.
        let env_owned = session_environment(user, directory);
        let env: Vec<&[u8]> = env_owned.iter().map(String::as_bytes).collect();
        let ret = tairix_rt::spawn_attached_in(program, attach, directory.as_bytes(), args, &env);
        if ret < 0 {
            return Err(Errno::from_syscall(ret));
        }
        Ok(ret)
    }

    /// The write end of the pipe a login screen or a desktop waits on to be
    /// called to the screen, closed as it is dropped.
    struct CallPipe(u32);

    impl Drop for CallPipe {
        fn drop(&mut self) {
            let _ = tairix_rt::fs_close(self.0);
        }
    }

    /// A login screen or a desktop started and not yet called to the screen. One
    /// let go of uncalled leaves, and the seat it was given is nobody's again.
    struct Gate<'a> {
        pid: i64,
        pipe: CallPipe,
        called: bool,
        seat: &'a RtSeat,
        sink: LogSink,
    }

    impl<'a> Gate<'a> {
        /// Start the program `spawn` starts on the standard input it is handed,
        /// to wait there for its call, and give it `seat`: whoever is given it
        /// may ask what its screen runs, and prepares for that while its last
        /// holder leaves it.
        fn start(
            seat: &'a RtSeat,
            sink: LogSink,
            spawn: impl FnOnce(u32) -> Result<i64, Errno>,
        ) -> Result<Self, Errno> {
            let (read_end, write_end) = tairix_rt::pipe_create().map_err(Errno::from_syscall)?;
            let pipe = CallPipe(write_end);
            let started = spawn(read_end);
            // The program holds the end it reads.
            let _ = tairix_rt::fs_close(read_end);
            let pid = started?;
            seat::give(seat, Some(pid), &sink);
            Ok(Self {
                pid,
                pipe,
                called: false,
                seat,
                sink,
            })
        }

        /// Start `user`'s desktop.
        fn desktop(
            user: &AuthenticatedUser,
            seat: &'a RtSeat,
            broker: &Broker<'_>,
        ) -> Result<Self, Errno> {
            Self::start(seat, broker.sink, |call| {
                let attach = presenter_attach(user.uid.0, call);
                spawn_session(user, SessionKind::Graphical, &attach, broker)
            })
        }

        /// Call it to the screen, answering its PID.
        fn called(self) -> i64 {
            let pid = self.pid;
            self.call();
            pid
        }
    }

    impl Call for Gate<'_> {
        fn call(mut self) {
            self.called = true;
            // A program that is gone reads nothing, and its end says why.
            let _ = tairix_rt::fs_write(self.pipe.0, 0, &[1]);
        }
    }

    impl Drop for Gate<'_> {
        fn drop(&mut self) {
            if !self.called {
                seat::give(self.seat, None, &self.sink);
            }
        }
    }

    /// Runs one re-authenticated elevated command: spawn it as the target
    /// account on this console, in the requester's session, then a targeted
    /// `wait` for exactly that child. The session's shell is blocked in its `ipc_call` for the
    /// duration (a foreground elevated command, serialised per console), so
    /// the only child that can exit here is the elevated one.
    ///
    /// A non-blocking launch instead hands the started child to the
    /// server's tracking table, which reaps it on a later wake — the
    /// requester keeps running and can never wait on a child that is not
    /// its own. A wired launch does the same, after handing the requester its
    /// ends of the child's two pipes.
    struct RtElevateLauncher<'a> {
        server: &'a ConsoleServer,
        /// The caller the elevated program is run for; it lives in the
        /// caller's session and ends with it.
        requester: ProcId,
        /// The child a wired launch started for this request, ended should
        /// the reply naming its pipes not reach the requester.
        wired: Cell<Option<i64>>,
    }

    impl ElevateLauncher for RtElevateLauncher<'_> {
        fn run_as(&self, program: &str, argv: ElevateArgv<'_>, uid: u32) -> Result<i32, Errno> {
            let pid = spawn_elevated(program, argv, uid, self.requester)?;
            let mut status = 0i32;
            let wret = tairix_rt::wait_exit(pid, &mut status);
            if wret < 0 {
                return Err(Errno::from_syscall(wret));
            }
            Ok(status)
        }

        fn launch_as(&self, program: &str, uid: u32) -> Result<i64, Errno> {
            let pid = spawn_elevated(program, ElevateArgv::NONE, uid, self.requester)?;
            self.server.track_launched(Launched { pid, wired: false });
            Ok(pid)
        }

        fn launch_wired_as(&self, program: &str, uid: u32) -> Result<Wired, Errno> {
            let path = program.as_bytes();
            let mut hex = [0u8; tairix_abi::PROC_ID_HEX_LEN];
            let requester = self.requester.write_hex(&mut hex).as_bytes();
            let argv: [&[u8]; 2] = [path, requester];
            let (pid, input, output) = tairix_rt::spawn_piped(path, &argv, |wires| SpawnAttach {
                wires,
                ..elevated_attach(uid, self.requester)
            })?;
            self.server.track_launched(Launched { pid, wired: true });
            let handed = hand_over(pid, (input, output), self.requester);
            // A pending delegation holds its end open, so login's own copies
            // go whichever way the hand-over went.
            let _ = tairix_rt::fs_close(input);
            let _ = tairix_rt::fs_close(output);
            match handed {
                Ok(launch) => {
                    self.wired.set(Some(pid));
                    Ok(Wired { pid, launch })
                }
                Err(err) => {
                    let _ = tairix_rt::signal(pid, Signal::Kill);
                    Err(err)
                }
            }
        }

        fn capture_as(
            &self,
            program: &str,
            argv: ElevateArgv<'_>,
            uid: u32,
            out: &mut [u8],
        ) -> Result<Captured, Errno> {
            let (read_fd, write_fd) = tairix_rt::pipe_create().map_err(Errno::from_syscall)?;
            let spawned = spawn_captured(program, argv, uid, self.requester, write_fd);
            // The child holds its own clone of the write end from here, so
            // login's must go before the drain: a pipe reports end of
            // stream only once *every* write end is closed, and a broker
            // still holding one would read for ever.
            let _ = tairix_rt::fs_close(write_fd);
            let pid = match spawned {
                Ok(pid) => pid,
                Err(err) => {
                    let _ = tairix_rt::fs_close(read_fd);
                    return Err(err);
                }
            };
            let drained = drain_bounded(out, |buf| {
                tairix_rt::fs_read(read_fd, 0, buf).map_err(Errno::from_syscall)
            });
            let _ = tairix_rt::fs_close(read_fd);
            // Only now: a child that fills the pipe blocks until it is
            // emptied, so reaping before the drain would wait on a program
            // that is itself waiting on this end.
            let mut status = 0i32;
            let wret = tairix_rt::wait_exit(pid, &mut status);
            if wret < 0 {
                return Err(Errno::from_syscall(wret));
            }
            match drained? {
                Some(len) => Ok(Captured::Output {
                    exit_code: status,
                    len,
                }),
                None => Ok(Captured::Overran { exit_code: status }),
            }
        }
    }

    /// Hand `requester` the ends `input` and `output` of the pipes wired to
    /// login's child `pid`: delegations naming the requester's attested
    /// instance, beside the child's own as the kernel attests it.
    fn hand_over(
        pid: i64,
        (input, output): (u32, u32),
        requester: ProcId,
    ) -> Result<WiredLaunch, Errno> {
        let instance = tairix_rt::child_origin(pid)?.proc_id();
        let grant = |fd| {
            let handle = Errno::syscall_result(tairix_rt::fd_grant(fd, 0, requester, 0))?;
            // The kernel mints handles from one: zero is no delegation.
            core::num::NonZeroU64::new(handle).ok_or(Errno::OutOfRange)
        };
        Ok(WiredLaunch {
            instance,
            input: grant(input)?,
            output: grant(output)?,
        })
    }

    /// Spawn one elevated `program` as `uid` with its standard output wired
    /// to `write_fd` and its standard input closed, returning its PID.
    ///
    /// Not [`spawn_elevated`]: a captured run is one nobody is watching, so
    /// its input is closed rather than left on the caller's console, where
    /// a program that prompted would silently steal the keyboard. Its
    /// `stderr` joins its output, so the window that asked reads why it
    /// failed in the program's own words.
    fn spawn_captured(
        program: &str,
        argv: ElevateArgv<'_>,
        uid: u32,
        requester: ProcId,
        write_fd: u32,
    ) -> Result<i64, Errno> {
        let attach = tairix_abi::SpawnAttach {
            wires: [
                FdWire::Closed,
                FdWire::Handle(write_fd),
                FdWire::Handle(write_fd),
                FdWire::Closed,
            ],
            ..elevated_attach(uid, requester)
        };
        let mut vector: Vec<&[u8]> = Vec::with_capacity(argv.len() + 1);
        vector.push(program.as_bytes());
        vector.extend(argv.iter().map(str::as_bytes));
        let ret = tairix_rt::spawn_attached(program.as_bytes(), &attach, &vector, &[]);
        if ret < 0 {
            return Err(Errno::from_syscall(ret));
        }
        Ok(ret)
    }

    /// Spawn one elevated `program` as `uid` on login's own console with the
    /// argument vector `argv`, returning its PID.
    ///
    /// The single spawn both elevation forms take, so a blocking run and a
    /// non-blocking launch can never start a program under different terms.
    ///
    /// A request that carries no arguments takes the plain spawn, so the
    /// program receives its own registered defaults exactly as it always
    /// has; one that carries some is given `program` as its argument zero
    /// and the request's arguments after it, because a program reads its
    /// arguments from index one and an argument passed first would be read
    /// as the program's name and never seen.
    fn spawn_elevated(
        program: &str,
        argv: ElevateArgv<'_>,
        uid: u32,
        requester: ProcId,
    ) -> Result<i64, Errno> {
        let attach = elevated_attach(uid, requester);
        let ret = if argv.is_empty() {
            tairix_rt::spawn_in(program.as_bytes(), &attach)
        } else {
            let mut vector: Vec<&[u8]> = Vec::with_capacity(argv.len() + 1);
            vector.push(program.as_bytes());
            vector.extend(argv.iter().map(str::as_bytes));
            tairix_rt::spawn_attached(program.as_bytes(), &attach, &vector, &[])
        };
        if ret < 0 {
            return Err(Errno::from_syscall(ret));
        }
        Ok(ret)
    }

    /// Launches the authenticated record's shell of choice **as the
    /// authenticated user** through the `spawn` syscall and supervises the
    /// session until it ends (`plans/SPAWN.md` SP3/SP6). Login authenticated the account, so it drops the
    /// shell into that user's kernel-attested credential (uid, primary gid,
    /// supplementary groups) at spawn — privilege only ever switches
    /// user at process creation, never by a running process mutating its own
    /// identity (no setuid-self). The kernel resolves the full credential
    /// from the authoritative identity table, so login chooses *which* user
    /// but never fabricates the identity; it holds `CAP_SPAWN_AS_USER`, and
    /// the shell still receives only its own registered program grant
    /// intersected with that user's ceiling. The child stays on login's own
    /// console, anchoring a session of its own.
    ///
    /// With a [`ConsoleServer`] bound, the wait multiplexes the shell child
    /// with this console's elevation endpoint (`plans/CAPABILITY_USE.md`
    /// CU5): a posted request is re-authenticated and served while the shell
    /// blocks in its `ipc_call`, and the shell's own exit ends the session
    /// exactly as before. Without one (no console-backed streams, bind
    /// refused) the launcher degrades to the plain blocking `wait` — the
    /// session is unaffected; only elevation is unavailable, audited at
    /// startup.
    struct RtLauncher<'a> {
        server: Option<&'a ConsoleServer>,
        broker: &'a Broker<'a>,
        directory: &'a dyn ElevateDirectory,
        seat: &'a RtSeat,
    }

    /// What every endpoint login serves decides through: the authenticator,
    /// the one per-account guess meter, and the audit sink.
    ///
    /// The meter is charged by the login screen, every elevation, and the
    /// text prompt alike, so guesses cannot be spread between surfaces, and
    /// it outlives every round: a cooldown earned in one survives the next.
    struct Broker<'a> {
        authenticator: &'a dyn Authenticator,
        meter: &'a RefCell<AttemptBudget>,
        sink: LogSink,
    }

    /// The broker's meter as the text prompt charges it, on the monotonic
    /// clock.
    struct RtMeter<'a>(&'a RefCell<AttemptBudget>);

    impl GuessMeter for RtMeter<'_> {
        fn retry_after(&self, account: &str) -> Duration64 {
            self.0.borrow().retry_after(account, monotonic_now())
        }

        fn charge(&self, account: &str, accepted: bool) {
            let mut meter = self.0.borrow_mut();
            if accepted {
                meter.note_success(account);
            } else {
                meter.note_failure(account, monotonic_now());
            }
        }
    }

    impl SessionLauncher for RtLauncher<'_> {
        fn launch(
            &self,
            user: &AuthenticatedUser,
            kind: SessionKind,
        ) -> Result<SessionOutcome, Errno> {
            // Text runs the account's recorded shell; graphical runs the OS
            // desktop-session bundle (one mapping, defined in the library
            // beside `SessionKind`). Both are spawned **as the authenticated
            // user**: the desktop session's seat lease, input drains, and
            // frame region are that user's authority (its manifest ∩ the
            // account ceiling), never login's.
            let pid = match kind {
                SessionKind::Text => {
                    spawn_session(user, kind, &text_session_attach(user.uid.0), self.broker)?
                }
                SessionKind::Graphical => Gate::desktop(user, self.seat, self.broker)?.called(),
            };
            if let Some(server) = self.server {
                server.cue(SoundEvent::Login);
            }
            let watched = match self.server.filter(|server| server.elevate.is_some()) {
                Some(server) => server.supervise_child(pid, |token| {
                    if let (TOKEN_ELEVATE, Some(endpoint)) = (token, server.elevate) {
                        server.serve_elevate(endpoint, self.broker, self.directory);
                    }
                    Watch::Keep
                })?,
                None => Watched::Exited(plain_wait(pid)?),
            };
            let exit_code = match watched {
                Watched::Exited(code) => code,
                // The text round keeps no session-table entry, so no session
                // it starts can step aside; the wait can only have ended on
                // an exit, which this reap collects.
                Watched::Released => plain_wait(pid)?,
            };
            // A session the loader refused never ran, so nobody logged out.
            if let (Some(server), None) = (self.server, tairix_abi::load_failure_reason(exit_code))
            {
                server.cue(SoundEvent::Logout);
            }
            Ok(SessionOutcome { kind, exit_code })
        }
    }

    /// Whether a graphical round reached a session, or gave up on the login
    /// screen and must run the text login instead.
    enum GraphicalOutcome {
        /// A session ran and ended; open a fresh round.
        Completed,
        /// No login screen could reach an accepted verdict; run the text
        /// login this round.
        Degraded,
    }

    /// The authenticated account a `session-v1` `Accepted` verdict named,
    /// captured from the seam the broker verifies through.
    ///
    /// The broker answers a verdict and starts nothing — deliberately, so a
    /// compromised login screen cannot choose which program runs as the
    /// authenticated user. The authority therefore learns *who* was accepted
    /// from its own injected authenticator rather than from anything the
    /// login screen said.
    struct Accepted<'a> {
        inner: &'a dyn Authenticator,
        user: RefCell<Option<AuthenticatedUser>>,
    }

    impl<'a> Accepted<'a> {
        fn new(inner: &'a dyn Authenticator) -> Self {
            Self {
                inner,
                user: RefCell::new(None),
            }
        }

        /// The account accepted this round, consuming it.
        fn take(&self) -> Option<AuthenticatedUser> {
            self.user.borrow_mut().take()
        }

        /// The account accepted so far this round.
        fn named(&self) -> Option<AuthenticatedUser> {
            self.user.borrow().clone()
        }
    }

    impl Authenticator for Accepted<'_> {
        fn authenticate(&self, credentials: &Credentials<'_>) -> Result<AuthenticatedUser, Errno> {
            let outcome = self.inner.authenticate(credentials);
            if let Ok(user) = &outcome {
                *self.user.borrow_mut() = Some(user.clone());
            }
            outcome
        }

        fn authenticate_uid(
            &self,
            uid: u32,
            password: Secret<'_>,
        ) -> Result<AuthenticatedUser, Errno> {
            self.inner.authenticate_uid(uid, password)
        }
    }

    /// One graphical login round: put the login screen up, serve it, and
    /// bring the account it authenticated to the foreground
    /// (`plans/NEW-DESKTOP-LOGIN.md` G4).
    struct GraphicalRound<'a> {
        server: &'a ConsoleServer,
        session_endpoint: u64,
        broker: &'a Broker<'a>,
        seat: &'a RtSeat,
    }

    impl<'a> GraphicalRound<'a> {
        /// Run the round: restart a login screen that reaches no verdict,
        /// and degrade to the text login once the budget is spent.
        fn run(&self, db: Option<&UsersDb>, live: &mut LiveSessions) -> GraphicalOutcome {
            for _ in 0..GREETER_ATTEMPTS {
                forget_ended_sessions(live, session_gone, &self.broker.sink);
                let accepted = Accepted::new(self.broker.authenticator);
                let mut ahead = Ahead::default();
                // The chooser's account list reads the session table for its
                // live flags and a served request may write it, so this borrow
                // ends before the table is used below.
                let served = {
                    let mut accounts = DbAccounts::new(db, &mut *live);
                    self.server
                        .drain_session(&mut accounts, &accepted, self.broker);
                    self.serve_greeter(&mut accounts, &accepted, &mut ahead)
                };
                let Some(user) = accepted.take() else {
                    match served {
                        Ok(()) => self.audit(
                            Level::Warn,
                            events::GREETER_FAILED,
                            "login screen ended with no login",
                            "-",
                        ),
                        Err(errno) => self.greeter_refused(errno),
                    }
                    continue;
                };
                self.present(&user, &mut ahead, live, db);
                return GraphicalOutcome::Completed;
            }
            // A broken login screen must never leave the machine
            // impossible to log in to: say so where the person at the
            // console can read it, and on the audit trail.
            write_stderr_line(
                "login: the graphical login screen could not start; using the text login.",
            );
            self.audit(
                Level::Warn,
                events::GREETER_DEGRADED,
                "graphical login degraded to the text login",
                "-",
            );
            GraphicalOutcome::Degraded
        }

        /// Start one login screen, call it to the screen once nobody else holds
        /// that, and serve `session-v1` until it exits, starting `ahead` the
        /// desktop of the account it is told is accepted.
        ///
        /// It loads while a desktop that stepped aside still fades.
        fn serve_greeter(
            &self,
            directory: &mut DbAccounts<'_>,
            accepted: &Accepted<'_>,
            ahead: &mut Ahead<Gate<'a>>,
        ) -> Result<(), Errno> {
            // The login screen runs as its own service account: it draws and
            // types, and holds no authority to read the user database or
            // start a process. It reads no file either, so the machine's zone
            // reaches its clock as data, the way `TZ` reaches any program.
            let zone = machine_zone_variable();
            let env: Vec<&[u8]> = zone.iter().map(String::as_bytes).collect();
            let screen = Gate::start(self.seat, self.broker.sink, |call| {
                let attach = presenter_attach(GREETER_UID.0, call);
                let ret =
                    tairix_rt::spawn_attached(GREETER_RUN_PATH.as_bytes(), &attach, &[], &env);
                if ret < 0 {
                    return Err(Errno::from_syscall(ret));
                }
                Ok(ret)
            })?;
            seat::clear(self.seat, &self.broker.sink);
            let pid = screen.called();
            let _ = self.server.supervise_child(pid, |token| {
                match token {
                    TOKEN_SESSION => {
                        // Nothing presents while the login screen is up, so a
                        // step-aside cannot be honoured here and the greeter
                        // is watched until it exits.
                        let _ = self.server.serve_session(
                            self.session_endpoint,
                            directory,
                            accepted,
                            self.broker,
                        );
                        if let Some(user) = accepted.named() {
                            let let_go = ahead.accepted(
                                &user.username,
                                directory.is_live(&user.username),
                                || {
                                    let desktop = Gate::desktop(&user, self.seat, self.broker);
                                    desktop.ok().map(|desktop| (desktop.pid, desktop))
                                },
                            );
                            if let Some(pid) = let_go {
                                self.server.track_launched(Launched { pid, wired: false });
                            }
                        }
                    }
                    TOKEN_ELEVATE => {
                        if let Some(endpoint) = self.server.elevate {
                            self.server.serve_elevate(endpoint, self.broker, directory);
                        }
                    }
                    _ => {}
                }
                Watch::Keep
            });
            Ok(())
        }

        /// Bring `user`'s desktop session to the foreground and supervise it
        /// until it ends or steps aside.
        ///
        /// The two ways supervision ends are kept apart. A session that
        /// **exited** loses its table entry and is audited as ended. One that
        /// **stepped aside** keeps both its processes and its entry, so the
        /// next round offers it as live and can resume it, but no claim on the
        /// screen it leaves; the broker already audited that decision, so
        /// nothing is recorded twice.
        fn present(
            &self,
            user: &AuthenticatedUser,
            ahead: &mut Ahead<Gate<'_>>,
            live: &mut LiveSessions,
            db: Option<&UsersDb>,
        ) {
            let Some(pid) = self.bring_up(user, ahead, live) else {
                return;
            };
            let watched = {
                let mut accounts = DbAccounts::new(db, &mut *live);
                self.server.supervise_child(pid, |token| {
                    match token {
                        TOKEN_SESSION => {
                            return self.server.serve_session(
                                self.session_endpoint,
                                &mut accounts,
                                self.broker.authenticator,
                                self.broker,
                            );
                        }
                        TOKEN_ELEVATE => {
                            if let Some(endpoint) = self.server.elevate {
                                self.server.serve_elevate(endpoint, self.broker, &accounts);
                            }
                        }
                        _ => {}
                    }
                    Watch::Keep
                })
            };
            let code = match watched {
                Ok(Watched::Released) => {
                    seat::give(self.seat, None, &self.broker.sink);
                    return;
                }
                Ok(Watched::Exited(code)) => Some(code),
                Err(_) => None,
            };
            match end_session(live, &user.username, code, &self.broker.sink) {
                SessionEnd::LoggedOut => self.server.cue(SoundEvent::Logout),
                SessionEnd::NeverRan(reason) => {
                    // Read on the text console until the next login screen has it.
                    seat::give(self.seat, None, &self.broker.sink);
                    write_stderr_line(format_args!(
                        "login: the desktop session of {} could not be started: {reason}",
                        user.username
                    ));
                }
            }
        }

        /// Call `user`'s desktop to the screen the login screen has just left:
        /// the one the account left running, else the one started `ahead`, else
        /// a new one. `None` where there is none to show.
        ///
        /// An account that already has a live session is **resumed** through
        /// its wake mailbox; a second desktop is never started for one
        /// account. A wake that cannot be delivered means the session may be
        /// gone, so it is reaped non-blockingly to find out: a reaped
        /// session leaves the table and a fresh desktop starts, while one
        /// that is still running keeps its entry and the round returns to the
        /// login screen rather than duplicating it.
        fn bring_up(
            &self,
            user: &AuthenticatedUser,
            ahead: &mut Ahead<Gate<'_>>,
            live: &mut LiveSessions,
        ) -> Option<i64> {
            if let Some((task, mailbox)) = live
                .get(&user.username)
                .map(|session| (session.pid(), session.wake_endpoint()))
            {
                let Ok(pid) = i64::try_from(task) else {
                    self.launch_failed("live desktop session cannot be supervised", user);
                    return None;
                };
                seat::give(self.seat, Some(pid), &self.broker.sink);
                if RtWaker.wake(mailbox, SessionWake::Foreground) {
                    let _ = live.set_foreground(&user.username);
                    self.audit(
                        Level::Info,
                        events::SESSION_RESUMED,
                        "desktop session resumed",
                        &user.username,
                    );
                    return Some(pid);
                }
                // It was not told, so it is not on its way.
                seat::give(self.seat, None, &self.broker.sink);
                if reap_if_exited(pid).is_none() {
                    self.launch_failed("live desktop session could not be resumed", user);
                    return None;
                }
                // It was already gone, so its slot frees for a fresh one.
                let _ = live.remove(&user.username);
            }
            let started = match ahead.call(&user.username) {
                Some(pid) => Ok(pid),
                None => Gate::desktop(user, self.seat, self.broker).map(Gate::called),
            };
            let Ok(pid) = started else {
                self.launch_failed("desktop session could not be started", user);
                return None;
            };
            // An account with an entry was resumed above, so this insert cannot
            // collide.
            let _ = live.insert(&user.username, user.uid.0, pid.unsigned_abs());
            self.audit(
                Level::Info,
                events::SESSION_STARTED,
                "desktop session started",
                &user.username,
            );
            self.server.cue(SoundEvent::Login);
            Some(pid)
        }

        fn launch_failed(&self, message: &str, user: &AuthenticatedUser) {
            self.audit(
                Level::Warn,
                events::SESSION_LAUNCH_FAILED,
                message,
                &user.username,
            );
        }

        /// Say why the login screen could not be started, on the console and
        /// in the log; the round then tries again, as for one that ended.
        fn greeter_refused(&self, errno: Errno) {
            let reason = alloc::format!("{errno}");
            write_stderr_line(format_args!(
                "login: the login screen could not be started: {reason}"
            ));
            log(
                &self.broker.sink,
                &Event {
                    level: Level::Warn,
                    id: events::GREETER_FAILED,
                    message: "login screen could not be started",
                    fields: &[Field {
                        key: "reason",
                        value: FieldValue::Str(&reason),
                    }],
                },
            );
        }

        fn audit(&self, level: Level, id: EventId, message: &str, user: &str) {
            log(
                &self.broker.sink,
                &Event {
                    level,
                    id,
                    message,
                    fields: &[Field {
                        key: "user",
                        value: FieldValue::Str(user),
                    }],
                },
            );
        }
    }

    /// Read the user database through the capability-gated `users_db_read`
    /// syscall and classify it for [`supervise()`] as a [`DbLoad`].
    ///
    /// * `WouldBlock` (the kernel's pending signal) → [`DbLoad::Pending`]:
    ///   the root is still being mounted, so `login` waits without prompting
    ///   and leaves the console to an encrypted root's `ARXFS passphrase:`
    ///   prompt (`plans/PI.md` P11).
    /// * A delivered, valid database → [`DbLoad::Present`].
    /// * Any other refusal (no database held once the unlock resolved, no
    ///   capability) or text that failed the `users-v1` validation →
    ///   [`DbLoad::Absent`]: the caller wires the deny-all authenticator.
    ///
    /// The intermediate buffer holds credential records, so it is zeroed
    /// before release. [`supervise()`] calls this
    /// before each round, so a database installed after `login` started —
    /// the design-B order, where `login` is spawned before the in-kernel
    /// unlock kthread mounts the root — is picked up by the next round
    /// instead of a stale answer being cached for the process's lifetime.
    fn load_users_db() -> DbLoad {
        // Held for one read; the stack it runs on is sized for it.
        #[allow(clippy::large_stack_arrays)]
        let mut buf = [0u8; MAX_DB_LEN];
        // The wrapper returns the raw `-errno` on failure; `WouldBlock` is the only one that means "retry", every
        // other refusal fails closed to the deny-all prompt.
        let pending = Errno::WouldBlock.to_syscall();
        let state = match tairix_rt::users_db_read(&mut buf) {
            Ok(len) => match core::str::from_utf8(&buf[..len])
                .ok()
                .and_then(|text| UsersDb::parse(text).ok())
            {
                Some(db) => DbLoad::Present(db),
                None => DbLoad::Absent,
            },
            Err(code) if code == pending => DbLoad::Pending,
            Err(_) => DbLoad::Absent,
        };
        wipe(&mut buf);
        state
    }

    /// The session type this round runs by default: the operator's one-boot
    /// Supervisor choice (`continue text` / `continue gui`) where they made
    /// one, otherwise the administrator-configured `os.loginType` store
    /// value. The precedence itself lives in the library beside
    /// [`SessionKind`], so the rule has one definition.
    ///
    /// Both inputs are re-read each round: a `configure os.loginType`
    /// change takes effect at the next prompt, and the kernel's record of
    /// the boot choice is immutable, so re-reading it costs a register
    /// read and can never go stale.
    fn session_default() -> SessionKind {
        effective_session_kind(tairix_rt::boot_session(), configured_session_default())
    }

    /// The administrator-configured boot-default session type
    /// (`os.loginType`): this performs the I/O and hands what it found to
    /// [`configured_session_kind`], the one definition of what it means.
    ///
    /// One read of the document answers both questions, and
    /// [`ConfigStore::from_read`] is the one definition of what its refusal
    /// meant — an offline volume withholds the default rather than
    /// overriding an administrator's opposite choice, while a live volume
    /// that holds no readable document takes it.
    fn configured_session_default() -> SessionKind {
        // One bounded read suffices: the engine refuses any document longer
        // than its own ceiling, so a store that does not fit this buffer
        // could never parse anyway.
        // One byte past the engine's ceiling, so an over-long document is
        // refused rather than parsed as a truncated prefix.
        let mut buf = [0u8; tairix_sysconfig::MAX_CONFIG_LEN + 1];
        configured_session_kind(ConfigStore::from_read(read_config_document(&mut buf)))
    }

    /// Read the machine configuration as it stands into `buf`, yielding the
    /// bytes it holds or the refusal that stopped the read:
    /// [`Errno::NotFound`] where neither layer exists, and the administrator's
    /// layer's own refusal — never the image's layer in its place — where that
    /// one exists but cannot be read.
    ///
    /// `buf` is one byte longer than the parse ceiling, so a read that fills
    /// it proves the file is over-long and is refused
    /// ([`Errno::LengthOutOfRange`]) — a truncated prefix could otherwise
    /// parse as a valid but partial document.
    fn read_config_document(buf: &mut [u8]) -> Result<&[u8], Errno> {
        let read = SystemConfigFile::System.read_effective(|path| match read_layer(path, buf) {
            Ok(len) => Ok(Some(len)),
            Err(Errno::NotFound) => Ok(None),
            Err(err) => Err(err),
        })?;
        let len = read.ok_or(Errno::NotFound)?;
        buf.get(..len).ok_or(Errno::OutOfRange)
    }

    /// Read the configuration layer at `path` into `buf`, answering its length.
    fn read_layer(path: &str, buf: &mut [u8]) -> Result<usize, Errno> {
        let ret = tairix_rt::fs_open(path.as_bytes(), OpenFlags::READ, 0);
        if ret < 0 {
            return Err(Errno::from_syscall(ret));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        // `ret >= 0` checked above; descriptors are small kernel indices.
        let fd = ret as u32;
        let outcome = tairix_rt::fs_read(fd, 0, buf);
        let _ = tairix_rt::fs_close(fd);
        let len = outcome.map_err(Errno::from_syscall)?;
        if len >= buf.len() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(len)
    }

    /// Whether a graphical session can be launched on this round, and what
    /// stops it when it cannot.
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum Graphical {
        /// The desktop and login-screen bundles are installed, and a display
        /// service answers.
        Available,
        /// No desktop bundle is installed.
        NoDesktop,
        /// No login-screen bundle is installed.
        NoGreeter,
        /// Nothing answers the display rendezvous, with the call's refusal.
        NoDisplay(Errno),
    }

    impl Graphical {
        /// A stable label for the log.
        const fn label(self) -> &'static str {
            match self {
                Self::Available => "available",
                Self::NoDesktop => "no desktop bundle",
                Self::NoGreeter => "no login screen bundle",
                Self::NoDisplay(_) => "no display service",
            }
        }
    }

    /// Probe whether a graphical session can be launched on this round: the
    /// desktop bundle and the login screen that collects its credential are
    /// installed, **and** a display service is live. Re-probed per round and
    /// whenever an idle text prompt is told something it rests on moved, so
    /// a service or bundle that arrives after boot arms a configured
    /// graphical default, and one that vanished degrades it to text again.
    /// Every refusal fails closed to the text shell, never an errored login.
    ///
    /// * **Bundle presence** — a read-only `fs_open` of each bundle's `Run`
    ///   through the secured VFS (per-inode authorisation under login's own
    ///   attested identity; `/System` is world-readable). The descriptor is
    ///   closed immediately: the probe wants existence, not bytes.
    /// * **Display service** — one `Query` call to the reserved
    ///   `DISPLAY_ENDPOINT`. Login holds no seat lease, so a live service
    ///   answers with a typed refusal — but *any* well-formed reply proves
    ///   a display service is serving the rendezvous (only a
    ///   `CAP_IPC_BIND_PRIVILEGED` holder can bind a reserved id), while an
    ///   unbound endpoint fails the call itself with `NotFound`. The probe
    ///   learns nothing about the seat and gains no authority.
    fn graphical_availability() -> Graphical {
        if !bundle_present(DESKTOP_RUN_PATH) {
            return Graphical::NoDesktop;
        }
        if !bundle_present(GREETER_RUN_PATH) {
            return Graphical::NoGreeter;
        }
        let request = DisplayRequest::Query {
            seat_id: SEAT_PRIMARY,
        }
        .to_le_bytes();
        let mut reply = [0u8; DISPLAY_MODE_REPLY_LEN];
        match tairix_rt::ipc_call(DISPLAY_ENDPOINT, &request, &mut reply) {
            Ok(_) => Graphical::Available,
            Err(code) => Graphical::NoDisplay(Errno::from_syscall(code)),
        }
    }

    /// Whether `path` can be opened read-only, closed again at once.
    ///
    /// An existence probe, not a load: it reads no bytes and keeps no
    /// descriptor, so it grants nothing and cannot leak one per round.
    fn bundle_present(path: &str) -> bool {
        let fd = tairix_rt::fs_open(path.as_bytes(), OpenFlags::READ, 0);
        if fd < 0 {
            return false;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        // `fd >= 0` checked above; descriptors are small kernel indices.
        let _ = tairix_rt::fs_close(fd as u32);
        true
    }

    /// Run one login round: prompt → authenticate → run the session to
    /// completion against `authenticator`. Returns `true` to open another
    /// round, `false` when the console is dead and the process should exit
    /// (PID 1 relaunches it). The session launcher serves this console's
    /// elevation endpoint (when bound) with the **same** authenticator the
    /// prompt used, so an elevation re-authenticates against exactly the
    /// database this round authenticated against.
    ///
    /// A round where a graphical login is possible — the two bundles are
    /// installed, a display service answers, the `session-v1` endpoint is
    /// bound, and the configured default asks for it — puts the graphical
    /// login screen up instead of the text prompt
    /// (`plans/NEW-DESKTOP-LOGIN.md` G4). Every absence, and a login screen
    /// that repeatedly fails, degrades to that text prompt in the same
    /// round; nothing here can leave the console without a way in.
    fn login_round(
        view: &dyn LoginView,
        (server, seat): (Option<&ConsoleServer>, &RtSeat),
        broker: &Broker<'_>,
        db: Option<&UsersDb>,
        live: &mut LiveSessions,
    ) -> bool {
        let sink = broker.sink;
        // Both re-read each round: a graphical login when this round can
        // start one and the resolved default asks for it, else text — never
        // an error.
        let graphical = graphical_availability();
        let session_default = session_default();
        let wants_graphical =
            graphical == Graphical::Available && session_default == SessionKind::Graphical;
        let session = server.and_then(|server| server.session.map(|endpoint| (server, endpoint)));
        record_round(
            sink,
            wants_graphical && session.is_some(),
            session_default,
            graphical,
        );
        if let (true, Some((server, endpoint))) = (wants_graphical, session) {
            let round = GraphicalRound {
                server,
                session_endpoint: endpoint,
                broker,
                seat,
            };
            if matches!(round.run(db, live), GraphicalOutcome::Completed) {
                return true;
            }
        }
        // A background session that died while this console ran text rounds
        // is reaped and forgotten here, as the graphical round does before
        // each login screen.
        forget_ended_sessions(live, session_gone, &sink);
        // The prompt is on the text console.
        seat::leave_to_text(seat, &sink);
        let accounts = DbAccounts::new(db, live);
        let launcher = RtLauncher {
            server,
            broker,
            directory: &accounts,
            seat,
        };
        let meter = RtMeter(broker.meter);
        let login = Login::new(LoginConfig {
            max_attempts: MAX_ATTEMPTS,
            graphical_available: graphical == Graphical::Available,
            session_default,
            // A text prompt chosen up front gives way to a graphical login
            // that arrives later. One the graphical round degraded to does
            // not, or a broken login screen would be retried at every move of
            // the display.
            may_give_way: session.is_some() && !wants_graphical,
            view,
            authenticator: broker.authenticator,
            meter: &meter,
            launcher: &launcher,
            sink: &sink,
        });
        match login.run() {
            // A finished session or an exhausted attempt budget both loop
            // back to a fresh prompt; the audit trail already records the
            // outcome.
            Ok(_) | Err(LoginError::TooManyAttempts | LoginError::SessionLaunch(_)) => true,
            Err(LoginError::Superseded) => {
                log(
                    &sink,
                    &Event {
                        level: Level::Info,
                        id: events::TEXT_ROUND_SUPERSEDED,
                        message: "login: the text prompt gave way to the graphical login",
                        fields: &[],
                    },
                );
                true
            }
            // A dead console cannot prompt again: exit rather than spin; PID 1 supervises and relaunches login.
            Err(LoginError::Console(_)) => false,
        }
    }

    /// Record the login a round chose, and what kept a graphical one from it.
    fn record_round(
        sink: LogSink,
        graphical_round: bool,
        session_default: SessionKind,
        graphical: Graphical,
    ) {
        let kind = if graphical_round {
            SessionKind::Graphical
        } else {
            SessionKind::Text
        };
        let fields = [
            Field {
                key: "login",
                value: FieldValue::Str(kind.label()),
            },
            Field {
                key: "default",
                value: FieldValue::Str(session_default.label()),
            },
            Field {
                key: "graphical",
                value: FieldValue::Str(graphical.label()),
            },
            Field {
                key: "display_error",
                value: match graphical {
                    Graphical::NoDisplay(errno) => FieldValue::Error(errno),
                    _ => FieldValue::Null,
                },
            },
        ];
        log(
            &sink,
            &Event {
                level: Level::Info,
                id: events::ROUND_CHOSEN,
                message: "login: round chose its login",
                fields: &fields,
            },
        );
    }

    /// Have the programs a graphical login starts read off the disk, and the font
    /// service the login screen waits for before it can show a word up, while the
    /// machine waits: first for its root, then for somebody to log in.
    ///
    /// The programs are read once the machine has its keyboard, and only while nothing
    /// else wants the disk, so nothing starting meanwhile is slowed. One that is not
    /// installed, or that the machine has no memory to keep, is loaded as it is started.
    fn prepare_graphical_login() {
        for program in GRAPHICAL_LOGIN_PROGRAMS {
            let ready = tairix_rt::spawn_prepare(program.as_bytes()) == 0;
            if ready && program == GREETER_RUN_PATH {
                // Let go at once: it lingers for the login screen, which takes an
                // interest of its own, and ends on a machine that logs in as text.
                let _ = connect(FONT_SERVICE_NAME).and_then(|()| disconnect(FONT_SERVICE_NAME));
            }
        }
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime
    /// is set up and routes its return value through the `exit` syscall.
    ///
    /// [`supervise()`] reloads the user database (and so re-wires the
    /// [`tairix_login::UsersAuthenticator`] or the fail-closed deny-all authenticator)
    /// before every round, so a database installed after this process
    /// started — design B spawns `login` before the root is mounted — is
    /// picked up by the next round rather than a stale
    /// "no database" answer being cached for the process's lifetime
    /// (`plans/PI.md` P11). It returns only when a round reports the console
    /// dead; PID 1 relaunches `login`.
    fn main() -> i32 {
        // Route each security-relevant decision through the kernel
        // diagnostic log (the serial UART on a debug build) rather than fd 2. The hash-chained system audit log stays kernel-side; this is the diagnostic channel.
        let sink = LogSink;
        // Bind this console's two rendezvous once for the process's lifetime
        // (an endpoint dies with the task). Each absence is audited and
        // takes away only its own facility: an `elevate` request then fails
        // closed at the missing endpoint, and a round with no `session-v1`
        // endpoint runs the text login rather than claiming a rendezvous
        // nothing answers.
        let server = ConsoleServer::bind();
        if server.as_ref().and_then(|server| server.elevate).is_none() {
            unavailable(
                sink,
                events::ELEVATE_UNAVAILABLE,
                "elevation endpoint unavailable; sessions run without a broker",
            );
        }
        if server.as_ref().and_then(|server| server.session).is_none() {
            unavailable(
                sink,
                events::SESSION_ENDPOINT_UNAVAILABLE,
                "session endpoint unavailable; rounds use the text login",
            );
        }
        let seat = RtSeat::watch();
        let _ = tairix_rt::thread::Thread::spawn(prepare_graphical_login);
        // The machine's live desktop sessions and the guess meter outlive a
        // round: switching between two logged-in accounts, and a cooldown
        // earned in one round, must survive into the next.
        let mut live = LiveSessions::new();
        let meter = RefCell::new(AttemptBudget::new());
        // While the database read is `Pending` (the root is still being
        // mounted) `supervise` calls this to **block** until the
        // database becomes available, so the in-kernel unlock kthread runs
        // and `login` neither prompts nor reads the console. The kernel
        // parks the task off the run queue and wakes it the instant the
        // unlock resolves (`users_db_wait`) — never the busy yield loop that
        // flooded the boot log with one `users_db_read` rejection per poll. The wait's result is advisory: `supervise`
        // re-reads the database on the next round regardless of whether the
        // wait was woken or timed out.
        // One view for the process's lifetime: the failed-attempt counter
        // accumulates across rounds until a session launches, and the
        // screen is re-entered at each round. The terminal geometry comes
        // from the console stream; a console that cannot report one gets
        // the classic 80×25 rather than no login at all.
        let size = tairix_rt::terminal_size(1)
            .map_or(Size::new(25, 80), |s| Size::new(s.rows(), s.cols()));
        let screen = Screen::new(StreamTty, TermType::Xterm256Color, size);
        let input = RtInputWait::new(sink);
        let view = CursesView::new(screen, RtStatusSource, RtConsoleMode, &input);
        supervise(
            &RtHashOffer,
            load_users_db,
            || {
                let _ = tairix_rt::users_db_wait(DB_WAIT_TIMEOUT_NS);
            },
            || await_display(display_awaited(), &input),
            |authenticator, db| {
                let broker = Broker {
                    authenticator,
                    meter: &meter,
                    sink,
                };
                login_round(&view, (server.as_ref(), &seat), &broker, db, &mut live)
            },
        );
        // The console is dead and this process is about to go, and every
        // session it started goes with it: tell each first, and give them
        // their bounded chance to close their applications.
        let told = end_live_sessions(&mut live, &RtWaker, &sink);
        await_ended(&told);
        1
    }

    /// Whether the session process `pid` is gone: reaped now, or no longer
    /// login's child at all, which leaves nothing to track or wait for.
    fn session_gone(pid: u64) -> bool {
        i64::try_from(pid).map_or(true, |pid| {
            !matches!(tairix_rt::try_reap(pid), Reap::Running)
        })
    }

    /// Wait for the sessions in `told` to exit, reaping each, until none is
    /// left or [`SESSION_END_GRACE`] has passed.
    ///
    /// Parked on one wait-set watching every one of them, never a poll; the
    /// set goes with this process. A session that cannot be watched is simply
    /// not waited for: this process's own exit ends it regardless.
    fn await_ended(told: &[u64]) {
        let Ok(set) = u64::try_from(tairix_rt::waitset_create()) else {
            return;
        };
        let mut left: Vec<u64> = told
            .iter()
            .copied()
            .filter(|&pid| {
                tairix_rt::waitset_ctl(set, WaitSetOp::Add, WaitSourceKind::Child, pid, pid) == 0
            })
            .collect();
        let deadline =
            tairix_rt::clock_get().saturating_add(SESSION_END_GRACE.saturating_total_nanos());
        while !left.is_empty() {
            let now = tairix_rt::clock_get();
            if now >= deadline {
                break;
            }
            let Ok(Some(_)) = tairix_rt::waitset_wait(set, deadline - now) else {
                break;
            };
            left.retain(|&pid| {
                if !session_gone(pid) {
                    return true;
                }
                let _ =
                    tairix_rt::waitset_ctl(set, WaitSetOp::Del, WaitSourceKind::Child, pid, pid);
                false
            });
        }
    }

    /// Offers each verified password's NT hash to the kernel through
    /// `ntlm_capture`, which keeps it only for an account whose SMB sign-in
    /// waits for one.
    struct RtHashOffer;

    impl HashOffer for RtHashOffer {
        fn offer(
            &self,
            uid: tairix_users::Uid,
            digest: &[u8; 32],
            hash: &tairix_crypto::ntlm::NtHash,
        ) {
            if let Err(errno) = tairix_rt::ntlm_capture(uid.0, digest, hash.as_bytes()) {
                let mut uid_buf = [0u8; 20];
                let mut errno_buf = [0u8; 20];
                log(
                    &LogSink,
                    &Event {
                        level: Level::Warn,
                        id: events::NT_HASH_OFFER_REFUSED,
                        message: "the kernel refused a verified password's NT hash",
                        fields: &[
                            Field {
                                key: "uid",
                                value: FieldValue::Str(tairix_util::fmt::format_u64(
                                    u64::from(uid.0),
                                    &mut uid_buf,
                                )),
                            },
                            Field {
                                key: "errno",
                                value: FieldValue::Str(tairix_util::fmt::format_u64(
                                    errno.unsigned_abs(),
                                    &mut errno_buf,
                                )),
                            },
                        ],
                    },
                );
            }
        }
    }

    /// Audit a rendezvous this process could not bind.
    fn unavailable(sink: LogSink, id: EventId, message: &str) {
        log(
            &sink,
            &Event {
                level: Level::Warn,
                id,
                message,
                fields: &[],
            },
        );
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program's real
// entry — the freestanding `tairix-rt` `_start` path — is not compiled, so
// this inert `main` keeps the crate building under the host tooling. It
// performs no I/O.
#[cfg(not(freestanding))]
fn main() {}
