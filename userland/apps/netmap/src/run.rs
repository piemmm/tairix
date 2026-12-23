//! The `netmap.app` bundle's `Run` entry point: the network map window.
//!
//! Everything with behaviour lives in the host-tested `tairix_netmap` engine;
//! this binary composes it over the live window channel. Every read of the
//! network's state and every call to the discovery service runs on the reader
//! worker, and every reverse DNS lookup on a second, so the loop only submits
//! and collects and the window answers within a frame whatever the network is
//! doing. The neighbour cache and routes change with no event to wake on, so
//! while a window is open the map is re-read on a one-shot deadline; the
//! discovery service rings the map's doorbell port, a member of the event
//! wait-set, when its answers move. A spread of services moving out or in owes
//! frames, each a one-shot deadline beside the refresh one. On the host it is
//! an inert stub.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    extern crate alloc;

    use alloc::boxed::Box;
    use alloc::collections::{BTreeMap, BTreeSet};
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use core::net::IpAddr;
    use core::num::NonZeroU8;

    use tairix_abi::discovery_ipc::DOORBELL_LEN;
    use tairix_abi::driver::display::{DamageRect, DisplayMode};
    use tairix_abi::input::KeyInput;
    use tairix_abi::latency::DEFAULT_FRAME_BUDGET_NS;
    use tairix_abi::net::{SocketAddr, SocketEcho, SocketId, SocketStreamEvent};
    use tairix_abi::net_ipc::{address_parts, ip_from_parts};
    use tairix_abi::time::NANOS_PER_SEC_U64;
    use tairix_abi::waitset::WaitSourceKind;
    use tairix_abi::window_ipc::{
        AppBarClick, AppMenuItemId, ClipboardKind, MenuOutcome, WindowEvent, WindowRegion,
        WindowSizing,
    };
    use tairix_abi::window_ipc::{MenuAnchor, MenuOwner};
    use tairix_abi::{Errno, FieldValue, ORIGIN_WIRE_LEN};
    use tairix_appdata::{Opening, Publication, PublishWorker, Refusal, RtHost, Settings};
    use tairix_controls::damage::{self, Repaint};
    use tairix_controls::Keystroke;
    use tairix_devids::{DbKind, DevIds};
    use tairix_discovery::{DiscoveryError, RtTransport, Session};
    use tairix_geometry::{Rect, Region};
    use tairix_input::InputEvent;
    use tairix_log::{Event, EventId, Field, Level};
    use tairix_netmap::events::{
        PROBE_FINISHED, PROBE_FINISHED_MESSAGE, PROBE_REFUSED, PROBE_STARTED,
    };
    use tairix_netmap::settings::{ProbePane, Request as SettingsRequest};
    use tairix_netmap::{
        discover, layout, settings, win_sizing, AdvertisedService, Collect, Command, Discovery,
        Finding, Inventory, MapView, NodeMenu, OpenSession, Pass, Posture, Probe, ProbeAction,
        ProbeProfile, ProbeSettings, Reaction, Snapshot, Survey, Target, Turn, Turns, REFRESH_NS,
        WIN_HEIGHT, WIN_WIDTH,
    };
    use tairix_procinfo::IpcTransport;
    use tairix_raster::Surface;
    use tairix_resolver::RtDnsTransport;
    use tairix_rt::work::{Worker, WorkerGuard};
    use tairix_rt::{LogSink, PrivatePort, WaitSet};
    use tairix_theme::ThemeRegistry;
    use tairix_window::app::WindowPane;
    use tairix_window::app::{self, AppWindow, Wake, EXIT_CHANNEL_LOST};
    use tairix_window::menu::MenuStatements;
    use tairix_window::{
        damage_in, held_modifiers, key_input_event, pinch_input_events, pointer_input_events,
        pointer_point, scroll_input_events, Answer as Landed, DeclaredTip, Desktop, EventDrain,
        EventError, EventMailbox, EventSource, Parked, PostedRequest, Refused, WindowClient,
        WindowEvents,
    };

    /// The name this program states its refusals under.
    const APP_NAME: &str = "netmap";
    /// The window's title once the network has been read at least once.
    const APP_TITLE: &str = "Network Map";
    /// The window's title before the first read lands, so a window opened on
    /// an empty map says it is still gathering rather than reading as blank.
    const LOADING_TITLE: &str = "Network Map — Reading…";
    /// The smallest window the map and its panel are usable in, logical.
    const MIN_WIDTH: u32 = 480;
    const MIN_HEIGHT: u32 = 360;
    /// The reader's wake token on the event wait-set.
    const READER_TOKEN: u64 = app::FIRST_APP_TOKEN;
    /// The namer's wake token on the event wait-set.
    const NAMER_TOKEN: u64 = app::FIRST_APP_TOKEN + 1;
    /// The discovery doorbell's token on the event wait-set.
    const DOORBELL_TOKEN: u64 = app::FIRST_APP_TOKEN + 2;
    /// The prober's wake token on the event wait-set.
    const PROBER_TOKEN: u64 = app::FIRST_APP_TOKEN + 3;
    /// The settings publisher's wake token on the event wait-set.
    const PUBLISH_TOKEN: u64 = app::FIRST_APP_TOKEN + 4;
    /// The system log, which says what was probed.
    static LOG_SINK: LogSink = LogSink;
    /// Doorbells the port holds: one ring says "collect", so a few cover a
    /// burst the loop has not yet drained.
    const DOORBELL_CAPACITY: usize = 4;
    /// Jobs the reader queues: a read and a discovery collect at most, each
    /// asked for only while none of its kind is outstanding.
    const READER_QUEUE: usize = 2;
    /// Reverse lookups the namer queues; the rest wait for the next read.
    const NAMER_QUEUE: usize = 16;
    /// Turns the prober queues: the next is asked for only once the last is in.
    const PROBER_QUEUE: usize = 1;

    /// A request to the reader.
    enum Job {
        /// Read the network's state now.
        Read,
        /// Collect what the discovery service holds, and bring its requests in
        /// line, asking it to name these link-local addresses.
        Discover(BTreeSet<IpAddr>),
    }

    /// What the discovery service holds for the map now.
    struct Discovered {
        services: Vec<AdvertisedService>,
        names: BTreeMap<IpAddr, String>,
        truncated: bool,
        refused: Option<DiscoveryError>,
        stalled: Option<DiscoveryError>,
        /// Work was left for the next read: an ask stalled, or a lost
        /// request held back.
        unsettled: bool,
        locked_out: bool,
    }

    /// The reader's answer.
    enum Answer {
        Network(Snapshot),
        Discovered(Result<Discovered, DiscoveryError>),
    }

    /// What the reader keeps from one job to the next: the doorbell its
    /// discovery session rings, the session once one opened, and the bundled
    /// table of hardware makers once it was read.
    struct Reader {
        doorbell: u64,
        discovery: Option<(Session<RtTransport>, Discovery)>,
        /// The open session, for the doorbell drain to match.
        open_session: Arc<OpenSession>,
        makers: Option<Result<DevIds<Vec<u8>>, String>>,
    }

    impl Reader {
        /// The bundle's OUI table, read and validated once and kept, or why
        /// it cannot be had.
        fn makers(&mut self) -> Result<&DevIds<Vec<u8>>, &str> {
            self.makers
                .get_or_insert_with(|| {
                    let bytes = tairix_devids::bundled::load(DbKind::Oui, APP_NAME)
                        .map_err(|err| err.to_string())?;
                    DevIds::parse(DbKind::Oui, bytes)
                        .map_err(|err| format!("the table of makers is damaged ({err})"))
                })
                .as_ref()
                .map_err(String::as_str)
        }

        fn discover(&mut self, named: &BTreeSet<IpAddr>) -> Result<Discovered, DiscoveryError> {
            if self.discovery.is_none() {
                let session = Session::open(RtTransport, self.doorbell)?;
                self.open_session.open(session.id());
                self.discovery = Some((session, Discovery::new(discover::BOUNDS, REFRESH_NS)));
            }
            let Some((session, engine)) = self.discovery.as_mut() else {
                return Err(DiscoveryError::Unavailable);
            };
            let collected = (|| {
                while session.collect(&mut |entry| engine.apply(entry))? {}
                Ok(())
            })();
            if let Err(err) = collected {
                // A session the service has lost is opened afresh next time.
                self.discovery = None;
                self.open_session.close();
                return Err(err);
            }
            engine.reconcile(
                session,
                &discover::segment_roots(named),
                tairix_rt::clock_get(),
            );
            Ok(Discovered {
                services: discover::advertised(engine.services()),
                names: discover::names(engine.names()),
                truncated: engine.truncated(),
                refused: engine.refused().copied(),
                stalled: engine.stalled().copied(),
                unsettled: engine.stalled().is_some() || engine.deferred(),
                locked_out: discover::locked_out(engine),
            })
        }
    }

    fn read(reader: &mut Reader, job: &mut Job) -> Answer {
        match job {
            Job::Read => {
                let mut snapshot = Snapshot::read(&IpcTransport);
                match reader.makers() {
                    Ok(table) => snapshot.name_vendors(table),
                    Err(why) => snapshot.vendors = Err(String::from(why)),
                }
                Answer::Network(snapshot)
            }
            Job::Discover(named) => Answer::Discovered(reader.discover(named)),
        }
    }

    type ReadWorker = Worker<Reader, Job, Answer, tairix_util::defer::JobQueue<Job, Answer>>;

    /// One reverse DNS answer: `None` when the address has no name, or the
    /// refusal of the transport that would have asked.
    struct Named {
        addr: IpAddr,
        name: Result<Option<String>, Errno>,
    }

    /// Look `addr` up over the namer's one transport, opened on first use.
    fn name(transport: &mut Option<RtDnsTransport>, addr: &mut IpAddr) -> Named {
        let name = match transport {
            Some(transport) => Ok(transport.reverse_name(*addr)),
            None => RtDnsTransport::open().map(|mut opened| {
                let name = opened.reverse_name(*addr);
                *transport = Some(opened);
                name
            }),
        };
        Named { addr: *addr, name }
    }

    type NameWorker =
        Worker<Option<RtDnsTransport>, IpAddr, Named, tairix_util::defer::JobQueue<IpAddr, Named>>;

    /// How long the prober works before it answers with what it found: how soon
    /// a change of posture takes hold, and how often the map shows its progress.
    const TURN_NS: u64 = NANOS_PER_SEC_U64 / 2;
    /// Delivered echo frames the prober's port holds: an answer to every echo
    /// the fastest posture can have in flight.
    const ECHO_DELIVER_CAPACITY: usize = ProbeProfile::THOROUGH.echoes_outstanding();
    /// Delivered stream events the prober's port holds before it drains them.
    const STREAM_DELIVER_CAPACITY: usize = ProbeProfile::THOROUGH.connects;
    /// The prober's own wait-set tokens: the two delivery ports it parks on.
    const PROBE_ECHO_TOKEN: u64 = 1;
    const PROBE_STREAM_TOKEN: u64 = 2;

    /// What the prober is to do from here on.
    struct Brief {
        posture: Posture,
        survey: Survey,
    }

    /// What one turn of the prober came to.
    struct Progress {
        findings: Vec<Finding>,
        /// Whether it has more to do at once.
        unfinished: bool,
        /// Why the stack would not send some of this pass's probes.
        refused: Option<Errno>,
    }

    /// The probe engine, and the sockets and buffers its thread drives it with:
    /// one echo socket per family, a stream socket for each connect in flight,
    /// and the wait-set it parks on.
    struct Prober {
        probe: Probe,
        posture: Posture,
        echo_port: PrivatePort,
        stream_port: PrivatePort,
        set: WaitSet,
        echo_v4: Option<SocketId>,
        echo_v6: Option<SocketId>,
        /// Each outstanding connect's socket and the engine token it answers.
        connects: Vec<(SocketId, u64)>,
        stream_buf: Vec<u8>,
        /// Why the stack refused a probe of the pass under way.
        refused: Option<Errno>,
        /// The refusal last recorded in the log.
        recorded: Option<Errno>,
    }

    impl Prober {
        /// The prober, its delivery ports and the wait-set over them.
        fn open() -> Result<Self, Errno> {
            let echo_port = PrivatePort::bind(SocketEcho::HEADER_LEN, ECHO_DELIVER_CAPACITY)?;
            let stream_port =
                PrivatePort::bind(SocketStreamEvent::MAX_WIRE_LEN, STREAM_DELIVER_CAPACITY)?;
            let set = WaitSet::create()?;
            set.add(WaitSourceKind::Port, echo_port.id(), PROBE_ECHO_TOKEN)?;
            set.add(WaitSourceKind::Port, stream_port.id(), PROBE_STREAM_TOKEN)?;
            Ok(Self {
                probe: Probe::new(),
                posture: Posture::Passive,
                echo_port,
                stream_port,
                set,
                echo_v4: None,
                echo_v6: None,
                connects: Vec::new(),
                stream_buf: alloc::vec![0u8; SocketStreamEvent::MAX_WIRE_LEN],
                refused: None,
                recorded: None,
            })
        }

        fn brief(&mut self, Brief { posture, survey }: Brief) {
            self.posture = posture;
            match posture.profile() {
                Some(profile) => self.probe.brief(profile, survey),
                None => self.probe.pause(),
            }
        }

        /// Work until the turn is over or nothing is left to do now, answering
        /// whether there is.
        fn work(&mut self) -> bool {
            let ends_ns = tairix_rt::clock_get().saturating_add(TURN_NS);
            loop {
                let now = tairix_rt::clock_get();
                if now >= ends_ns {
                    return true;
                }
                match self.probe.poll(now) {
                    ProbeAction::Begin { hosts } => {
                        self.refused = None;
                        self.record_start(hosts);
                    }
                    ProbeAction::SendEcho { target, sequence } => {
                        if let Err(err) = self.send_echo(target, sequence) {
                            self.probe.fail_echo(sequence);
                            self.refuse(err);
                            // With no socket to send from every other probe
                            // would be refused alike, so the rest wait for the
                            // next turn the map asks for.
                            if self.echo_socket_missing(target) {
                                return false;
                            }
                        }
                    }
                    ProbeAction::OpenConnect {
                        target,
                        port,
                        token,
                    } => {
                        if let Err(err) = self.open_connect(target, port, token) {
                            self.probe.fail_connect(token);
                            self.refuse(err);
                        }
                    }
                    ProbeAction::CloseConnect { token } => self.close_connect(token),
                    ProbeAction::Wait { until_ns } => {
                        if let Err(err) = self.set.wait_until(until_ns.min(ends_ns)) {
                            self.refuse(err);
                            return false;
                        }
                        self.drain_echo();
                        self.drain_stream();
                    }
                    ProbeAction::Finish(pass) => self.record_finish(pass),
                    ProbeAction::Idle => return false,
                }
            }
        }

        fn echo_slot(&mut self, target: Target) -> &mut Option<SocketId> {
            if target.addr.is_ipv4() {
                &mut self.echo_v4
            } else {
                &mut self.echo_v6
            }
        }

        fn echo_socket_missing(&mut self, target: Target) -> bool {
            self.echo_slot(target).is_none()
        }

        fn send_echo(&mut self, target: Target, sequence: u16) -> Result<(), Errno> {
            let to = socket_addr(target, 0);
            let port = self.echo_port.id();
            let slot = self.echo_slot(target);
            let socket = match *slot {
                Some(socket) => socket,
                None => *slot.insert(tairix_rt::net::icmp_echo_socket(to.family, port)?),
            };
            let sent = tairix_rt::net::send_echo(
                socket,
                Some(to),
                Some(target.interface),
                sequence,
                None,
                &[],
            );
            if sent.is_err_and(|err| err != Errno::NetworkUnreachable) {
                // A network service that restarted holds no socket of ours, so
                // the next probe opens another.
                *slot = None;
                let _ = tairix_rt::net::close(socket);
            }
            sent
        }

        fn open_connect(&mut self, target: Target, port: u16, token: u64) -> Result<(), Errno> {
            let to = socket_addr(target, port);
            let socket = tairix_rt::net::stream_socket(to.family, self.stream_port.id())?;
            let opened = tairix_rt::net::connect(socket, to, Some(target.interface));
            if opened.is_ok() {
                self.connects.push((socket, token));
            } else {
                let _ = tairix_rt::net::close(socket);
            }
            opened
        }

        fn close_connect(&mut self, token: u64) {
            if let Some(at) = self.connects.iter().position(|(_, held)| *held == token) {
                let (socket, _) = self.connects.swap_remove(at);
                let _ = tairix_rt::net::close(socket);
            }
        }

        fn drain_echo(&mut self) {
            let mut frame = [0u8; SocketEcho::HEADER_LEN];
            while let Ok(echo) = tairix_rt::net::recv_echo(self.echo_port.id(), &mut frame) {
                self.probe.answer_echo(
                    echo.sequence,
                    ip_from_parts(echo.source.family, echo.source.addr),
                    echo.outcome,
                    echo.reply_hop_limit.map(NonZeroU8::get),
                );
            }
        }

        fn drain_stream(&mut self) {
            while let Ok(event) =
                tairix_rt::net::stream_recv(self.stream_port.id(), &mut self.stream_buf)
            {
                let (socket, open) = match event {
                    SocketStreamEvent::Connected { socket } => (socket, true),
                    SocketStreamEvent::Closed { socket, .. } => (socket, false),
                    _ => continue,
                };
                if let Some(at) = self.connects.iter().position(|(held, _)| *held == socket) {
                    let (socket, token) = self.connects.swap_remove(at);
                    self.probe.answer_connect(token, open);
                    let _ = tairix_rt::net::close(socket);
                }
            }
        }

        fn record_start(&self, hosts: usize) {
            record(
                PROBE_STARTED,
                "netmap: reachability probe started",
                &[
                    Field {
                        key: "posture",
                        value: FieldValue::Str(self.posture.token()),
                    },
                    count("targets", hosts),
                ],
            );
        }

        fn record_finish(&mut self, pass: Pass) {
            if self.refused.is_none() {
                self.recorded = None;
            }
            record(
                PROBE_FINISHED,
                PROBE_FINISHED_MESSAGE,
                &[count("live", pass.live), count("silent", pass.silent)],
            );
        }

        /// Hold why a probe was refused, recording it only when it is news: a
        /// refusal that stands meets every probe of a pass.
        fn refuse(&mut self, err: Errno) {
            self.refused = Some(err);
            if self.recorded.replace(err) != Some(err) {
                record(
                    PROBE_REFUSED,
                    "netmap: reachability probe refused",
                    &[Field {
                        key: "error",
                        value: FieldValue::Error(err),
                    }],
                );
            }
        }
    }

    /// Where `target` is reached, at `port`.
    fn socket_addr(target: Target, port: u16) -> SocketAddr {
        let (family, addr) = address_parts(target.addr);
        SocketAddr { family, addr, port }
    }

    /// A counted field of a log record.
    fn count(key: &'static str, value: usize) -> Field<'static> {
        Field {
            key,
            value: FieldValue::UnsignedInt(u64::try_from(value).unwrap_or(u64::MAX)),
        }
    }

    /// Give the prober one turn, on a fresh brief first where one was sent.
    fn probe_turn(prober: &mut Prober, brief: &mut Option<Brief>) -> Progress {
        if let Some(brief) = brief.take() {
            prober.brief(brief);
        }
        let unfinished = prober.work();
        Progress {
            findings: prober.probe.take_findings(),
            unfinished,
            refused: prober.refused,
        }
    }

    type ProbeWorker = Worker<
        Prober,
        Option<Brief>,
        Progress,
        tairix_util::defer::JobQueue<Option<Brief>, Progress>,
    >;

    /// Put one line in the system log, best-effort.
    fn record(id: EventId, message: &str, fields: &[Field<'_>]) {
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level: Level::Info,
                id,
                message,
                fields,
            },
        );
    }

    /// The production event source: the app's own authenticated mailbox,
    /// parked on with the worker's wake until the earlier of the refresh and
    /// the next animation frame.
    struct RtEventSource<'a> {
        mailbox: EventMailbox,
        set: u64,
        reader: &'a ReadWorker,
        namer: &'a NameWorker,
        prober: Option<&'a ProbeWorker>,
        publisher: &'a Publisher,
        doorbell: Option<&'a PrivatePort>,
        open_session: &'a OpenSession,
        deadlines: &'a Deadlines,
        desktop_moved: &'a Cell<bool>,
        rung: &'a Cell<bool>,
    }

    /// The two one-shot deadlines the loop parks against, each `None` when
    /// unarmed: the next re-read of the network, and the next animation frame.
    #[derive(Default)]
    struct Deadlines {
        refresh_ns: Cell<Option<u64>>,
        frame_ns: Cell<Option<u64>>,
    }

    impl Deadlines {
        fn earliest(&self) -> Option<u64> {
            match (self.refresh_ns.get(), self.frame_ns.get()) {
                (Some(refresh), Some(frame)) => Some(refresh.min(frame)),
                (refresh, frame) => refresh.or(frame),
            }
        }

        /// Whether `cell`'s deadline has come at `now`, disarming it if so.
        fn take_due(cell: &Cell<Option<u64>>, now: u64) -> bool {
            let due = cell.get().is_some_and(|deadline| now >= deadline);
            if due {
                cell.set(None);
            }
            due
        }
    }

    impl RtEventSource<'_> {
        /// Drain the doorbell port, noting whether the discovery service rang
        /// the open session: anything else posted there — another process's
        /// message, a ring for a session already given up — is dropped
        /// unread, so it can make the map collect nothing.
        fn drain_doorbell(&self) {
            let Some(doorbell) = self.doorbell else {
                return;
            };
            let mut frame = [0u8; DOORBELL_LEN];
            let mut sender = [0u8; ORIGIN_WIRE_LEN];
            while let Ok(len) = tairix_rt::ipc_recv(doorbell.id(), &mut frame, &mut sender) {
                if self.open_session.rung_by(&sender, &frame[..len]) {
                    self.rung.set(true);
                }
            }
        }
    }

    impl EventDrain for RtEventSource<'_> {
        fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
            self.mailbox.try_next(event)
        }
    }

    impl EventSource for RtEventSource<'_> {
        fn park(&mut self) -> Result<Parked, Errno> {
            let Some(woken) = app::park_until_due(self.set, self.deadlines.earliest())? else {
                return Ok(Parked::Interrupted);
            };
            match woken {
                // Each readiness is a level, so an undrained one would turn the
                // park into a spin.
                Wake::App(READER_TOKEN) => {
                    self.reader.wake().drain();
                    Ok(Parked::Interrupted)
                }
                Wake::App(NAMER_TOKEN) => {
                    self.namer.wake().drain();
                    Ok(Parked::Interrupted)
                }
                Wake::App(PROBER_TOKEN) => {
                    if let Some(prober) = self.prober {
                        prober.wake().drain();
                    }
                    Ok(Parked::Interrupted)
                }
                Wake::App(PUBLISH_TOKEN) => {
                    self.publisher.wake().drain();
                    Ok(Parked::Interrupted)
                }
                Wake::App(DOORBELL_TOKEN) => {
                    self.drain_doorbell();
                    Ok(Parked::Interrupted)
                }
                Wake::PressureChanged => {
                    tairix_font::trim_glyph_cache();
                    Ok(Parked::Served)
                }
                Wake::DesktopChanged => {
                    self.desktop_moved.set(true);
                    Ok(Parked::Interrupted)
                }
                Wake::Event | Wake::PressureUnchanged | Wake::App(_) => Ok(Parked::Served),
            }
        }
    }

    /// Declare the icon-bar presence: the information row and *Quit*, the
    /// session raising the window or asking for one. A refusal is reported and
    /// the map carries on without a slot of its own.
    fn declare_app_bar(client: &mut WindowClient<app::RtWindowTransport>, endpoint: u64) {
        let declared = tairix_window::info_and_quit(endpoint, AppBarClick::RaiseOrOpen)
            .map_err(|err| alloc::format!("{err:?}"))
            .and_then(|bar| {
                client
                    .set_app_bar(&bar)
                    .map_err(|err| alloc::format!("{err}"))
            });
        if let Err(reason) = declared {
            app::report(
                APP_NAME,
                format_args!("no icon-bar presence ({reason}); carrying on without one"),
            );
        }
    }

    /// What one delivered event concluded.
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum Acted {
        Idle,
        Changed,
        Close,
        Open,
        Quit,
    }

    /// The program's whole state.
    struct NetMap {
        window: AppWindow,
        desktop: Desktop,
        themes: ThemeRegistry,
        view: MapView,
        inventory: Inventory,
        mode: DisplayMode,
        /// Whether the network has been read at least once, which the window's
        /// title reflects: a window opened before the first read says it is
        /// still gathering.
        loaded: bool,
        /// What the last read could not see, stated on the map.
        read_notices: Vec<String>,
        /// Why the advertised services are missing or incomplete, if they are.
        discovery_notice: Option<String>,
        /// Why hosts are not named by DNS, if they cannot be.
        naming_notice: Option<String>,
        /// Why nothing can be probed at all, if nothing can.
        no_prober: Option<String>,
        /// Why the stack would not send some of the last pass's probes.
        probe_refused: Option<Errno>,
        /// Whether the stored posture could not be read, and none was chosen
        /// since.
        unreadable_choice: bool,
        /// What may be probed, as of the last read.
        survey: Survey,
        /// The context menu asked for and not yet answered.
        menu: Option<MenuStatements<Box<NodeMenu>>>,
        /// The tooltip last declared over the window.
        tip: DeclaredTip,
        /// The probe posture, published off the loop and read at start.
        choice: Publication<ProbeSettings>,
        /// The settings window, while it is open.
        settings: Option<SettingsPane>,
        /// The event endpoint the settings window opens on.
        event_endpoint: u64,
        /// The map's first window, whose refusal leaves the map nothing to be.
        first_window: Option<u64>,
    }

    impl NetMap {
        fn canvas(&self) -> Rect {
            Rect::new(0, 0, self.mode.width_px, self.mode.height_px)
        }

        /// Open the map's window and present its first frame, answering the
        /// reserved exit code for a window that could not be asked for; the
        /// desktop's refusal arrives later.
        fn open(&mut self, event_endpoint: u64) -> Result<(), i32> {
            let scale = self.desktop.scale();
            let sizing = win_sizing(
                scale.scale_length(MIN_WIDTH),
                scale.scale_length(MIN_HEIGHT),
            );
            let title = if self.loaded {
                APP_TITLE
            } else {
                LOADING_TITLE
            };
            self.window
                .open(event_endpoint, &self.mode, title, sizing)
                .map_err(|err| app::fail(APP_NAME, err.code(), err))?;
            self.tip = DeclaredTip::new();
            self.view.resize(self.canvas());
            let whole = DamageRect::full(&self.mode);
            if self.present(tairix_rt::clock_get(), whole).is_err() {
                let _ = self.window.close();
                return Err(app::fail(APP_NAME, EXIT_CHANNEL_LOST, "present refused"));
            }
            if self.first_window.is_none() {
                self.first_window = self.window.window_id();
            }
            Ok(())
        }

        /// Act on a request the session refused: the map's first window it
        /// would not open leaves the map nothing to be, answering why; a later
        /// one or the settings window it would not open never existed, and the
        /// map carries on without it.
        fn refused(&mut self, refused: &Refused) -> Option<&'static str> {
            app::report(APP_NAME, refused);
            let window = self.window.window_id();
            if self.window.refused(refused) {
                self.close_settings();
                self.menu = None;
                if window == self.first_window {
                    return Some("the desktop would not open the window");
                }
                return None;
            }
            let settings = self.settings.as_ref().map(SettingsPane::id);
            if settings.is_some_and(|pane| app::refused_create(refused, pane)) {
                self.settings = None;
            }
            if let PostedRequest::OpenMenu(open) = refused.request {
                if self
                    .menu
                    .as_ref()
                    .is_some_and(|shown| shown.open_id() == open)
                {
                    self.menu = None;
                }
            }
            None
        }

        /// Take every answer that has landed: a frame given back to the
        /// settings window presents what was drawn behind it, the map's the
        /// shell presents itself, and nothing else is asked for.
        fn take_answers(&mut self) {
            while let Some(answer) = self.window.take_answer() {
                let Landed::FrameReturned { window_id } = answer else {
                    continue;
                };
                let Self {
                    window, settings, ..
                } = self;
                if let Some(pane) = settings.as_mut().filter(|pane| pane.id() == window_id) {
                    if pane
                        .pane
                        .present_deferred(window.client(), &pane.surface)
                        .is_err()
                    {
                        pane.owed = Repaint::Whole;
                    }
                }
            }
        }

        /// Open the probe-settings window, on the posture now in force. A
        /// refusal is reported and the map carries on; a window already open is
        /// left as it is.
        fn open_settings(&mut self) {
            if self.settings.is_some() {
                return;
            }
            let posture = self.choice.live().posture;
            match SettingsPane::open(
                self.window.client(),
                self.event_endpoint,
                posture,
                &self.desktop,
                &self.themes,
            ) {
                Ok(pane) => self.settings = Some(pane),
                Err(reason) => app::report(
                    APP_NAME,
                    format_args!("probe settings not shown ({reason})"),
                ),
            }
        }

        /// Close the settings window if it is open.
        fn close_settings(&mut self) {
            if let Some(pane) = self.settings.take() {
                pane.close(self.window.client());
            }
        }

        /// Route an event the settings window owns to its pane, answering what
        /// it asked and owing whatever moved.
        fn apply_settings(&mut self, event: &WindowEvent, now: u64) -> Option<SettingsRequest> {
            let scale = self.desktop.scale();
            let theme = self.themes.active();
            let pane = self.settings.as_mut()?;
            let mut sink = Region::new();
            let request = match *event {
                WindowEvent::Pointer {
                    x,
                    y,
                    action,
                    modifiers,
                    ..
                } => {
                    let held = held_modifiers(modifiers);
                    let mut request = None;
                    for input in core::iter::once(held)
                        .chain(pointer_input_events(action, pointer_point(x, y)))
                    {
                        if let Some(asked) =
                            pane.content.on_pointer(&input, scale, theme, &mut sink)
                        {
                            request = Some(asked);
                        }
                    }
                    request
                }
                WindowEvent::Key {
                    key: pressed @ KeyInput::Pressed { .. },
                    ..
                } => Keystroke::pressed(key_input_event(pressed), now)
                    .and_then(|stroke| pane.content.on_key(stroke, scale, theme, &mut sink)),
                WindowEvent::CloseRequested { .. } => Some(SettingsRequest::Close),
                WindowEvent::ContentReleased { .. } => {
                    pane.pane.release_frames();
                    None
                }
                _ => None,
            };
            pane.owe(sink);
            request
        }

        /// Reflect the durable posture the store settled on in the open window.
        fn adopt_posture(&mut self, posture: Posture) {
            if let Some(pane) = self.settings.as_mut() {
                let mut sink = Region::new();
                pane.content.adopt(posture, &mut sink);
                pane.owe(sink);
            }
        }

        /// Re-fit the settings window for the desktop as it stands now, so a
        /// scale or theme change while it is open does not leave it rendering at
        /// the wrong size.
        fn refit_settings(&mut self) {
            let Some(pane) = self.settings.as_mut() else {
                return;
            };
            let wanted = pane.content.fit(self.desktop.scale(), self.themes.active());
            if wanted != (pane.surface.width(), pane.surface.height()) {
                let _ = pane.pane.resize_with(
                    self.window.client(),
                    &app::mode_for(wanted.0, wanted.1),
                    &mut pane.surface,
                );
            }
            pane.content
                .set_extent((pane.surface.width(), pane.surface.height()));
            pane.owed = Repaint::Whole;
        }

        /// Paint the settings window if it owes anything.
        fn paint_settings(&mut self) -> Result<(), Errno> {
            let (Some(pane), desktop, themes) =
                (self.settings.as_mut(), &self.desktop, &self.themes)
            else {
                return Ok(());
            };
            pane.paint(self.window.client(), desktop, themes)
        }

        /// Draw `area` of the map as it stands at `now_ns`, and present it.
        fn present(&mut self, now_ns: u64, area: DamageRect) -> Result<(), Errno> {
            let scale = self.desktop.scale();
            let theme = self.themes.active();
            let view = &mut self.view;
            self.window.present(area, |surface| {
                view.render(surface, scale, theme, now_ns);
            })
        }

        /// What a frame that only moves services repaints, or `None` with
        /// nothing of it in the window.
        fn frame_area(&mut self) -> Option<DamageRect> {
            let rect = self
                .view
                .frame_damage(self.desktop.scale(), self.themes.active())?;
            damage_in(&self.mode, rect)
        }

        /// Ask the desktop for the menu the view built, at the press that
        /// asked for it. The answer arrives as one `MenuClosed` naming the id
        /// minted here; a refusal is an answer, reported, and the map draws no
        /// menu of its own.
        fn open_menu(&mut self, asked: Result<Box<NodeMenu>, Errno>) {
            let menu = match asked {
                Ok(menu) => menu,
                Err(err) => {
                    app::report(APP_NAME, format_args!("menu not built ({err}); not shown"));
                    return;
                }
            };
            let Some(window_id) = self.window.window_id() else {
                return;
            };
            let at = menu.anchor();
            let anchor = match WindowRegion::new(at.x, at.y, 0, 0) {
                Ok(anchor) => anchor,
                Err(err) => {
                    app::report(
                        APP_NAME,
                        format_args!("menu anchor refused ({err}); not shown"),
                    );
                    return;
                }
            };
            match self.window.client().open_menu(
                MenuAnchor::Window {
                    window_id,
                    region: anchor,
                },
                menu.model(),
            ) {
                Ok(open_id) => self.menu = Some(MenuStatements::new(open_id, menu)),
                Err(err) => app::report(APP_NAME, format_args!("menu refused ({err}); not shown")),
            }
        }

        /// Act on the desktop's one answer to the menu opened as `open_id`,
        /// answering whether the picture changed. An answer naming any other
        /// open settles a gesture already over, so acting on it would run a
        /// stale command.
        fn menu_closed(
            &mut self,
            open_id: u64,
            (revision, outcome): (u32, MenuOutcome),
            now_ns: u64,
        ) -> bool {
            let Some(shown) = self.menu.take_if(|shown| shown.open_id() == open_id) else {
                return false;
            };
            match outcome {
                MenuOutcome::Chosen(item) => {
                    let command = shown
                        .chosen_from(revision)
                        .and_then(|rows| rows.command(item));
                    self.run(command, now_ns)
                }
                // The menu declares no quick-entry field.
                MenuOutcome::Entered(_) | MenuOutcome::Dismissed => false,
                MenuOutcome::Refused(reason) => {
                    let why = reason.describe();
                    app::report(APP_NAME, format_args!("no menu was shown: {why}"));
                    false
                }
            }
        }

        /// A row of the menu opened as `open_id` was chosen with the menu
        /// kept up: run it, then show the rows the view now offers there,
        /// answering whether the picture changed.
        fn menu_chosen(
            &mut self,
            open_id: u64,
            (revision, item): (u32, AppMenuItemId),
            now_ns: u64,
        ) -> bool {
            let Some(mut shown) = self.menu.take_if(|shown| shown.open_id() == open_id) else {
                return false;
            };
            let command = shown
                .chosen_from(revision)
                .and_then(|rows| rows.command(item));
            let changed = self.run(command, now_ns);
            match self.view.reopened(shown.shown()) {
                Some(Ok(rows)) if rows.model() != shown.shown().model() => {
                    self.restate(&mut shown, rows);
                }
                Some(Err(err)) => app::report(APP_NAME, format_args!("menu not rebuilt ({err})")),
                // Its node has gone, or the rows stand as they are.
                _ => {}
            }
            self.menu = Some(shown);
            changed
        }

        /// Ask the desktop to show `rows` in place of what `shown` shows.
        fn restate(&mut self, shown: &mut MenuStatements<Box<NodeMenu>>, rows: Box<NodeMenu>) {
            let Some(window_id) = self.window.window_id() else {
                return;
            };
            let revision = shown.next_revision();
            let restated = self.window.client().restate_menu(
                MenuOwner::Window(window_id),
                shown.open_id(),
                revision,
                rows.model(),
            );
            match restated {
                Ok(()) => shown.adopt(revision, rows),
                Err(err) => app::report(APP_NAME, format_args!("menu not restated ({err})")),
            }
        }

        /// Run `command`, a chosen row's, answering whether the picture
        /// changed.
        fn run(&mut self, command: Option<&Command>, now_ns: u64) -> bool {
            match command {
                Some(Command::Steer(steer)) => self.view.steer(steer, now_ns),
                Some(Command::Copy(text)) => {
                    self.copy(text);
                    false
                }
                Some(Command::OpenSettings) => {
                    self.open_settings();
                    false
                }
                None => false,
            }
        }

        /// Put `text` on the desktop clipboard from the map's window.
        fn copy(&mut self, text: &str) {
            let Some(window_id) = self.window.window_id() else {
                return;
            };
            let put =
                self.window
                    .client()
                    .set_clipboard(window_id, ClipboardKind::Text, text.as_bytes());
            if let Err(err) = put {
                app::report(APP_NAME, format_args!("nothing was copied ({err})"));
            }
        }

        /// Declare the tooltip for the plate under the pointer, or withdraw
        /// the last one.
        fn declare_tip(&mut self, now_ns: u64) {
            let Some(window_id) = self.window.window_id() else {
                return;
            };
            let wanted = self.view.tip(self.desktop.scale(), now_ns);
            self.tip.declare(
                self.window.client(),
                window_id,
                wanted
                    .as_ref()
                    .map(|(region, line)| (*region, line.as_str())),
            );
        }

        fn adopt(&mut self, answer: Answer) {
            match answer {
                Answer::Network(snapshot) => {
                    self.read_notices = snapshot.apply(&mut self.inventory);
                }
                Answer::Discovered(Ok(discovered)) => {
                    self.inventory.replace_services(discovered.services);
                    self.inventory.replace_segment_names(discovered.names);
                    self.discovery_notice = if let Some(refusal) =
                        discovered.refused.filter(|_| discovered.locked_out)
                    {
                        Some(format!("Service discovery is not permitted: {refusal}"))
                    } else if let Some(refusal) = discovered.refused {
                        Some(format!("Some advertised services are not shown: {refusal}"))
                    } else if let Some(stall) = discovered.stalled {
                        Some(format!(
                            "Some advertised services are not shown yet: {stall}"
                        ))
                    } else if discovered.truncated {
                        Some(String::from(
                            "Not every advertised service is shown: the map's own bounds were reached",
                        ))
                    } else {
                        None
                    };
                }
                Answer::Discovered(Err(err)) => {
                    self.discovery_notice = Some(format!("Service discovery unavailable: {err}"));
                }
            }
        }

        /// Project the inventory into the map shown.
        fn rebuild(&mut self) {
            let mut map = self.inventory.build(tairix_rt::clock_get());
            layout(&mut map);
            self.view.set_map(map);
            self.state_notices();
        }

        /// State what the map cannot show, and why.
        fn state_notices(&mut self) {
            let mut notices = self.read_notices.clone();
            notices.extend(self.discovery_notice.clone());
            notices.extend(self.naming_notice.clone());
            notices.extend(self.probe_notice());
            self.view.set_notices(notices);
        }

        /// Why hosts are not probed, or not all of them.
        fn probe_notice(&self) -> Option<String> {
            if let Some(why) = &self.no_prober {
                return Some(format!("Hosts are not probed: {why}."));
            }
            if self.choice.live().posture.profile().is_none() {
                return Some(String::from(if self.unreadable_choice {
                    "Hosts are not probed: the saved probe setting could not be read."
                } else {
                    "Hosts are not probed: probing is off."
                }));
            }
            self.probe_refused
                .map(|err| format!("Some hosts could not be probed: {err}."))
        }

        /// What the prober is to do now: nothing while no one is looking.
        fn brief(&self) -> Brief {
            let posture = if self.window.is_open() {
                self.choice.live().posture
            } else {
                Posture::Passive
            };
            let survey = if posture.profile().is_some() {
                self.survey.clone()
            } else {
                Survey::default()
            };
            Brief { posture, survey }
        }

        /// Take in what the prober's last turn came to, answering whether the
        /// map moved.
        fn adopt_progress(&mut self, progress: Progress) -> bool {
            let mut moved = false;
            for finding in progress.findings {
                moved |= self.inventory.record_finding(finding);
            }
            if progress.refused == Some(Errno::PermissionDenied) {
                self.no_prober = Some(String::from("probing needs CAP_NET_RAW"));
                moved = true;
            } else if self.probe_refused != progress.refused {
                self.probe_refused = progress.refused;
                moved = true;
            }
            moved
        }

        /// Feed the input `event` carries to the view, opening any menu it
        /// asks for, and answer whether the picture changed; `None` for an
        /// event that carries no input.
        fn route_input(&mut self, event: &WindowEvent, now_ns: u64) -> Option<bool> {
            let scale = self.desktop.scale();
            let held = |modifiers| held_modifiers(modifiers);
            let mut asked = None;
            let view = &mut self.view;
            let mut route = |inputs: &mut dyn Iterator<Item = InputEvent>| {
                let mut changed = false;
                for input in inputs {
                    match view.on_input(&input, scale, now_ns) {
                        Reaction::Idle => {}
                        Reaction::Repaint => changed = true,
                        Reaction::Menu(menu) => asked = Some(menu),
                    }
                }
                changed
            };
            let changed = match *event {
                WindowEvent::Key { key, .. } => route(&mut core::iter::once(key_input_event(key))),
                WindowEvent::Pointer {
                    x,
                    y,
                    action,
                    modifiers,
                    ..
                } => route(
                    &mut core::iter::once(held(modifiers))
                        .chain(pointer_input_events(action, pointer_point(x, y))),
                ),
                WindowEvent::Scrolled {
                    x,
                    y,
                    dx,
                    dy,
                    modifiers,
                    ..
                } => route(
                    &mut core::iter::once(held(modifiers)).chain(scroll_input_events(
                        pointer_point(x, y),
                        dx,
                        dy,
                    )),
                ),
                WindowEvent::Pinch {
                    x,
                    y,
                    phase,
                    scale: ratio,
                    ..
                } => route(&mut pinch_input_events(pointer_point(x, y), phase, ratio)),
                _ => return None,
            };
            if let Some(menu) = asked {
                self.open_menu(menu);
            }
            Some(changed)
        }

        fn apply(&mut self, event: &WindowEvent, now_ns: u64) -> Acted {
            let changed = match *event {
                WindowEvent::CloseRequested { .. } => return Acted::Close,
                WindowEvent::AppBarMenu { item, .. } if tairix_window::is_quit(item) => {
                    return Acted::Quit
                }
                WindowEvent::AppBarDefault => return Acted::Open,
                WindowEvent::Key { .. }
                | WindowEvent::Pointer { .. }
                | WindowEvent::Scrolled { .. }
                | WindowEvent::Pinch { .. } => self.route_input(event, now_ns).unwrap_or(false),
                WindowEvent::Resized {
                    width_px,
                    height_px,
                    ..
                } => {
                    let mode = app::mode_for(width_px, height_px);
                    match self.window.resize(mode) {
                        app::Fitted::Adopted => {
                            self.mode = mode;
                            self.view.resize(self.canvas());
                        }
                        app::Fitted::Deferred => {}
                        app::Fitted::Kept => app::report(APP_NAME, app::SIZE_KEPT),
                    }
                    true
                }
                WindowEvent::RedrawRequested { .. } => true,
                WindowEvent::ContentReleased { .. } => {
                    self.window.release_frames();
                    false
                }
                WindowEvent::MenuClosed {
                    open_id,
                    revision,
                    outcome,
                    ..
                } => self.menu_closed(open_id, (revision, outcome), now_ns),
                WindowEvent::MenuChosen {
                    open_id,
                    revision,
                    item,
                    ..
                } => self.menu_chosen(open_id, (revision, item), now_ns),
                // The map opens no documents, pickers, drags or layer
                // surfaces, so none of their answers can arrive for it.
                WindowEvent::AlternateCloseRequested { .. }
                | WindowEvent::AppBarMenu { .. }
                | WindowEvent::AppBarEntered { .. }
                | WindowEvent::HostedSlotPressed { .. }
                | WindowEvent::MenuChildWanted { .. }
                | WindowEvent::MenuChildLeft { .. }
                | WindowEvent::TerrainChanged { .. }
                | WindowEvent::AlertClosed { .. }
                | WindowEvent::Authorised { .. }
                | WindowEvent::LayerPointer { .. }
                | WindowEvent::PointerMotion { .. }
                | WindowEvent::PointerLock { .. }
                | WindowEvent::ToolMoved { .. }
                | WindowEvent::Moved { .. }
                | WindowEvent::Restacked { .. }
                | WindowEvent::ScrollRequested { .. }
                | WindowEvent::Focus { .. }
                | WindowEvent::Minimized { .. }
                | WindowEvent::Shown { .. }
                | WindowEvent::FramePresented { .. }
                | WindowEvent::FilePicked { .. }
                | WindowEvent::PickCancelled { .. }
                | WindowEvent::FolderPicked { .. }
                | WindowEvent::SubtreePicked { .. }
                | WindowEvent::PathPicked { .. }
                | WindowEvent::DocumentsFolder { .. }
                | WindowEvent::DocumentsFolderRefused { .. }
                | WindowEvent::DragOver { .. }
                | WindowEvent::DragEnded { .. }
                | WindowEvent::SaveOffered { .. }
                | WindowEvent::SaveOfferEnded { .. }
                | WindowEvent::ItemsOffered { .. }
                | WindowEvent::ItemsOfferEnded { .. }
                | WindowEvent::FileOffered { .. }
                | WindowEvent::PreviewRendered { .. }
                | WindowEvent::OpenRequested => false,
            };
            if changed {
                Acted::Changed
            } else {
                Acted::Idle
            }
        }
    }

    /// The work the map has asked of its workers and not yet taken back.
    #[derive(Default)]
    struct Outstanding {
        /// A read of the network's state.
        read: bool,
        collect: Collect,
        /// The link-local addresses the last collect asked to be named.
        asked_names: BTreeSet<IpAddr>,
        /// Addresses handed to the namer and not yet answered.
        naming: BTreeSet<IpAddr>,
        /// The prober's turns.
        turns: Turns,
        /// An answer is already waiting: with no worker thread the job ran on
        /// this one, and no wake will come to say so.
        landed: bool,
    }

    impl Outstanding {
        fn ask_read(&mut self, reader: &ReadWorker) {
            if self.read {
                return;
            }
            if let Ok(landed) = reader.submit(Job::Read) {
                self.read = true;
                self.landed |= landed;
            }
        }

        fn ask_discover(&mut self, reader: &ReadWorker, inventory: &Inventory) {
            if self.collect != Collect::Due {
                return;
            }
            let named = inventory.link_local_hosts();
            if let Ok(landed) = reader.submit(Job::Discover(named.clone())) {
                self.collect = Collect::Asked { again: false };
                self.asked_names = named;
                self.landed |= landed;
            }
        }

        /// Hand the namer each routable host not yet named or being named,
        /// while it has room.
        fn ask_names(&mut self, namer: &NameWorker, inventory: &Inventory) {
            for addr in inventory.unnamed_hosts() {
                if self.naming.contains(&addr) {
                    continue;
                }
                let Ok(landed) = namer.submit(addr) else {
                    return;
                };
                self.naming.insert(addr);
                self.landed |= landed;
            }
        }

        /// Give the prober its next turn, if it is due one.
        fn ask_probe(&mut self, prober: &ProbeWorker, app_state: &NetMap) {
            let Some(turn) = self.turns.next() else {
                return;
            };
            let brief = (turn == Turn::Briefed).then(|| app_state.brief());
            if let Ok(landed) = prober.submit(brief) {
                self.turns.asked();
                self.landed |= landed;
            }
        }
    }

    /// The workers the loop hands work to.
    struct Workers<'a> {
        reader: &'a ReadWorker,
        namer: &'a NameWorker,
        /// The prober, where it has a thread of its own.
        prober: Option<&'a ProbeWorker>,
        /// The settings-store worker the posture is published through.
        publisher: &'a Publisher,
        /// Where collects start: off unless the reader can make them.
        collect: Collect,
        /// Whether the namer has a thread of its own, and so names hosts.
        naming: bool,
    }

    /// Which workers run on a thread of their own: one without runs its jobs
    /// on the event loop, which a blocking job must never stall.
    #[derive(Clone, Copy)]
    struct Threaded {
        reader: bool,
        namer: bool,
    }

    /// Say what the settings store refused, and show the posture it settled on.
    fn settings_answered(app_state: &mut NetMap, adopted: bool, refusals: &[Refusal]) {
        for refusal in refusals {
            app::report(APP_NAME, refusal);
        }
        if adopted {
            let posture = app_state.choice.adopted().posture;
            app_state.adopt_posture(posture);
        }
    }

    /// The chooser settled on `posture`: probe at it from now on, and write it
    /// off the loop.
    fn settle_posture(app_state: &mut NetMap, publisher: &Publisher, posture: Posture) {
        let was = *app_state.choice.live();
        app_state.choice.edit(&was, &ProbeSettings { posture });
        app_state.unreadable_choice = false;
        let job = app_state.choice.settle();
        let mut refusals = Vec::new();
        let adopted =
            tairix_appdata::submit_published(publisher, &mut app_state.choice, job, &mut refusals);
        settings_answered(app_state, adopted, &refusals);
    }

    /// The event loop: wait, drain the burst, then present at most once.
    #[allow(
        clippy::too_many_lines,
        reason = "one loop drains events, adopts every worker's answers and paints once"
    )]
    fn run(
        app_state: &mut NetMap,
        workers: &Workers<'_>,
        event_endpoint: u64,
        deadlines: &Deadlines,
        desktop_moved: &Cell<bool>,
        rung: &Cell<bool>,
        mut events: WindowEvents<RtEventSource<'_>>,
    ) -> i32 {
        let mut outstanding = Outstanding {
            collect: workers.collect,
            ..Outstanding::default()
        };
        outstanding.ask_read(workers.reader);
        outstanding.ask_discover(workers.reader, &app_state.inventory);
        let mut burst: Vec<WindowEvent> = Vec::new();
        loop {
            let first = if core::mem::take(&mut outstanding.landed) {
                None
            } else {
                match events.wait(app_state.window.client()) {
                    Ok(event) => event,
                    Err(EventError::Undecodable(_)) => None,
                    Err(EventError::Refused(refused)) => {
                        if let Some(why) = app_state.refused(&refused) {
                            return app::fail(APP_NAME, EXIT_CHANNEL_LOST, why);
                        }
                        None
                    }
                    Err(EventError::Mailbox(_)) => {
                        return app::fail(APP_NAME, EXIT_CHANNEL_LOST, "event channel lost")
                    }
                }
            };
            burst.clear();
            burst.extend(first);
            loop {
                match events.try_wait(app_state.window.client()) {
                    Ok(Some(event)) => burst.push(event),
                    Ok(None) | Err(EventError::Undecodable(_)) => break,
                    Err(EventError::Refused(refused)) => {
                        if let Some(why) = app_state.refused(&refused) {
                            return app::fail(APP_NAME, EXIT_CHANNEL_LOST, why);
                        }
                    }
                    Err(EventError::Mailbox(_)) => {
                        return app::fail(APP_NAME, EXIT_CHANNEL_LOST, "event channel lost")
                    }
                }
            }
            app_state.take_answers();

            let now = tairix_rt::clock_get();
            let mut repaint = false;
            if desktop_moved.replace(false) {
                match app::adopt_desktop(&mut app_state.desktop, &mut app_state.themes) {
                    Ok(changed) => {
                        app_state
                            .view
                            .set_motion(app_state.themes.active().motion());
                        app_state.refit_settings();
                        repaint |= changed;
                    }
                    Err(err) => {
                        app::report(APP_NAME, format_args!("desktop change refused: {err}"));
                    }
                }
            }
            if rung.replace(false) {
                outstanding.collect.moved();
            }
            let mut moved = false;
            let mut read_landed = false;
            let mut retitle = false;
            workers.reader.collect_landed(|answer| {
                match answer {
                    Answer::Network(_) => {
                        outstanding.read = false;
                        read_landed = true;
                        if app_state.window.is_open() {
                            deadlines
                                .refresh_ns
                                .set(Some(now.saturating_add(REFRESH_NS)));
                        }
                    }
                    Answer::Discovered(ref discovered) => {
                        outstanding
                            .collect
                            .answered(discovered.as_ref().map(|found| !found.unsettled));
                    }
                }
                app_state.adopt(answer);
                moved = true;
            });
            workers.namer.collect_landed(|named| {
                outstanding.naming.remove(&named.addr);
                // A refused transport answers nothing about the address, so
                // it is asked again after the next read.
                app_state.naming_notice = match named.name {
                    Ok(name) => {
                        app_state.inventory.record_dns_name(named.addr, name);
                        None
                    }
                    Err(err) => Some(format!("Hosts are not named by DNS: {err}")),
                };
                moved = true;
            });
            if let Some(prober) = workers.prober {
                prober.collect_landed(|progress| {
                    outstanding.turns.answered(progress.unfinished);
                    moved |= app_state.adopt_progress(progress);
                    if app_state.no_prober.is_some() {
                        outstanding.turns.refused();
                    }
                });
            }
            let mut refusals = Vec::new();
            let adopted = tairix_appdata::collect_published(
                workers.publisher,
                &mut app_state.choice,
                &mut refusals,
            );
            settings_answered(app_state, adopted, &refusals);
            if read_landed {
                app_state.survey = app_state.inventory.survey();
                app_state.inventory.forget_unreached(&app_state.survey);
                outstanding.turns.brief_moved();
            }
            if moved {
                app_state.rebuild();
                repaint = true;
                if app_state.inventory.link_local_hosts() != outstanding.asked_names {
                    outstanding.collect.moved();
                }
            }
            // Only after a read, so a namer that keeps refusing is asked once
            // per refresh rather than on every answer it gives.
            if read_landed {
                outstanding.collect.read_landed();
                if workers.naming {
                    outstanding.ask_names(workers.namer, &app_state.inventory);
                }
                retitle = !app_state.loaded;
                app_state.loaded = true;
            }
            for event in &burst {
                // An event the settings window owns is the pane's; everything
                // else is the map's.
                let for_settings = event.window_id().is_some()
                    && event.window_id() == app_state.settings.as_ref().map(SettingsPane::id);
                if for_settings {
                    match app_state.apply_settings(event, now) {
                        Some(SettingsRequest::Settle(posture)) => {
                            settle_posture(app_state, workers.publisher, posture);
                            app_state.state_notices();
                            outstanding.turns.brief_moved();
                            repaint = true;
                        }
                        Some(SettingsRequest::Close) => app_state.close_settings(),
                        None => {}
                    }
                    continue;
                }
                match app_state.apply(event, now) {
                    Acted::Quit => return 0,
                    Acted::Close => {
                        app_state.close_settings();
                        let _ = app_state.window.close();
                        app_state.menu = None;
                        deadlines.refresh_ns.set(None);
                        deadlines.frame_ns.set(None);
                        outstanding.turns.brief_moved();
                    }
                    Acted::Open => {
                        if app_state.open(event_endpoint).is_ok() {
                            outstanding.ask_read(workers.reader);
                        }
                    }
                    Acted::Changed => repaint = true,
                    Acted::Idle => {}
                }
            }
            if Deadlines::take_due(&deadlines.refresh_ns, now) {
                outstanding.ask_read(workers.reader);
            }
            let frame_due = Deadlines::take_due(&deadlines.frame_ns, now);
            outstanding.ask_discover(workers.reader, &app_state.inventory);
            if let Some(prober) = workers.prober {
                outstanding.ask_probe(prober, app_state);
            }
            // A frame that only moves services repaints what they can reach;
            // anything else may have moved the whole map.
            let area = if repaint {
                Some(DamageRect::full(&app_state.mode))
            } else if frame_due {
                app_state.frame_area()
            } else {
                None
            };
            if let Some(area) = area {
                if app_state.present(now, area).is_err() {
                    return app::fail(APP_NAME, EXIT_CHANNEL_LOST, "present refused");
                }
            } else if frame_due {
                // Nothing that moves is in sight, so nothing is drawn, but the
                // movement still runs its course.
                app_state.view.settle(now);
            }
            if (area.is_some() || frame_due) && app_state.window.is_open() {
                let next = app_state
                    .view
                    .next_frame_in(now, app_state.desktop.refresh());
                deadlines
                    .frame_ns
                    .set(next.map(|wait| now.saturating_add(wait)));
            }
            if app_state.paint_settings().is_err() {
                app::report(
                    APP_NAME,
                    "the settings window could not be drawn; closing it",
                );
                app_state.close_settings();
            }
            app_state.declare_tip(now);
            // Only once the frame carrying the first read is presented: the
            // session serves a window's requests in order, so the new title
            // reaches the screen with that frame rather than over the empty one.
            if retitle {
                if let Err(err) = app_state.window.set_title(APP_TITLE) {
                    app::report(APP_NAME, format_args!("window title not set ({err})"));
                }
            }
        }
    }

    /// The doorbell the discovery service rings when its answers move, a
    /// member of the event wait-set. A map that cannot have one still draws
    /// everything else, and the notice says why its services are missing.
    fn doorbell(set: u64) -> (Option<PrivatePort>, Option<String>) {
        let doorbell = PrivatePort::bind(DOORBELL_LEN, DOORBELL_CAPACITY).and_then(|port| {
            match tairix_rt::waitset_ctl(
                set,
                tairix_abi::waitset::WaitSetOp::Add,
                WaitSourceKind::Port,
                port.id(),
                DOORBELL_TOKEN,
            ) {
                0 => Ok(port),
                refused => Err(Errno::from_syscall(refused)),
            }
        });
        match doorbell {
            Ok(port) => (Some(port), None),
            Err(err) => (
                None,
                Some(format!(
                    "Service discovery unavailable: no doorbell ({err})"
                )),
            ),
        }
    }

    /// The reader, whose discovery session rings `doorbell` and is published
    /// in `open_session`, and the namer, each started on a thread of its own
    /// where one can be had and woken through the event wait-set, with which
    /// of them got one.
    ///
    /// # Errors
    ///
    /// The exit code, once the failure is stated.
    fn start_workers(
        set: u64,
        doorbell: u64,
        open_session: Arc<OpenSession>,
    ) -> Result<(Arc<ReadWorker>, Arc<NameWorker>, Threaded), i32> {
        let reader = Reader {
            doorbell,
            discovery: None,
            open_session,
            makers: None,
        };
        let (Ok(reader), Ok(namer)) = (
            Worker::queued(
                read,
                reader,
                tairix_rt::sync::WorkerWake::create(),
                READER_QUEUE,
            ),
            Worker::queued(
                name,
                None,
                tairix_rt::sync::WorkerWake::create(),
                NAMER_QUEUE,
            ),
        ) else {
            return Err(app::fail(
                APP_NAME,
                app::EXIT_NO_EVENTS,
                "no memory for the workers",
            ));
        };
        let (reader, namer) = (Arc::new(reader), Arc::new(namer));
        let mut threaded = Threaded {
            reader: true,
            namer: true,
        };
        for (started, role, has_thread) in [
            (
                Worker::start(&reader).map(drop),
                "reader",
                &mut threaded.reader,
            ),
            (
                Worker::start(&namer).map(drop),
                "namer",
                &mut threaded.namer,
            ),
        ] {
            if let Err(reason) = started {
                *has_thread = false;
                app::report(APP_NAME, format_args!("no {role} thread ({reason:?})"));
            }
        }
        for (wake, token, role) in [
            (reader.wake(), READER_TOKEN, "reader"),
            (namer.wake(), NAMER_TOKEN, "namer"),
        ] {
            if let Err(err) = app::watch_wake(set, wake, token) {
                return Err(app::fail(
                    APP_NAME,
                    app::EXIT_NO_EVENTS,
                    format_args!("{role} wake refused ({err})"),
                ));
            }
        }
        Ok((reader, namer, threaded))
    }

    /// Start the prober on a thread of its own, or say why it has none: it
    /// waits on the network, which the window's own thread never does.
    fn start_prober(set: u64) -> Result<Arc<ProbeWorker>, String> {
        let prober =
            Prober::open().map_err(|err| format!("the prober could not be set up ({err})"))?;
        let worker = Worker::queued(
            probe_turn,
            prober,
            tairix_rt::sync::WorkerWake::create(),
            PROBER_QUEUE,
        )
        .map_err(|_| String::from("there is no memory for the prober"))?;
        let worker = Arc::new(worker);
        Worker::start(&worker).map_err(|_| String::from("the prober needs a thread of its own"))?;
        app::watch_wake(set, worker.wake(), PROBER_TOKEN).map_err(|err| {
            worker.stop();
            format!("the prober's wake was refused ({err})")
        })?;
        Ok(worker)
    }

    /// The settings the store holds, and why its probe setting could not be
    /// read, where it could not: nothing is probed then until the user chooses
    /// again.
    fn load_settings() -> (ProbeSettings, bool) {
        let (loaded, refusals) =
            tairix_appdata::loaded(&Settings::open_without_defaults(&mut RtHost));
        for refusal in &refusals {
            app::report(APP_NAME, format_args!("probing is off: {refusal}"));
        }
        if refusals.is_empty() {
            (loaded, false)
        } else {
            (ProbeSettings::UNREADABLE, true)
        }
    }

    /// The worker the probe posture is written through, off the loop.
    type Publisher = PublishWorker<ProbeSettings>;

    /// The settings window on screen: its pane on the map's own channel, the
    /// picture retained between paints, and what of it is owed.
    struct SettingsPane {
        pane: WindowPane,
        surface: Surface,
        content: ProbePane,
        owed: Repaint,
    }

    impl SettingsPane {
        /// Open the window on `client`.
        fn open(
            client: &mut WindowClient<app::RtWindowTransport>,
            endpoint: u64,
            posture: Posture,
            desktop: &Desktop,
            themes: &ThemeRegistry,
        ) -> Result<Self, String> {
            let content = ProbePane::new(posture, desktop.scale(), themes.active());
            let (width, height) = content.extent();
            let surface = Surface::new(width, height)
                .ok_or_else(|| String::from("no memory for the window"))?;
            let mode = app::mode_for(width, height);
            let pane = WindowPane::open(
                client,
                endpoint,
                &mode,
                settings::TITLE,
                WindowSizing::Fixed,
            )
            .map_err(|err| alloc::format!("{err}"))?;
            Ok(Self {
                pane,
                surface,
                content,
                owed: Repaint::Whole,
            })
        }

        /// The session's id for the window.
        const fn id(&self) -> u64 {
            self.pane.id()
        }

        /// Owe what an event reported.
        fn owe(&mut self, sink: Region) {
            self.owed.merge(Repaint::Parts(sink));
        }

        /// Paint what is owed and present only that.
        fn paint(
            &mut self,
            client: &mut WindowClient<app::RtWindowTransport>,
            desktop: &Desktop,
            themes: &ThemeRegistry,
        ) -> Result<(), Errno> {
            if self.pane.content_released() {
                self.owed = Repaint::Whole;
            }
            if self.owed.is_clean() {
                return Ok(());
            }
            let area = self.owed.area(self.surface.width(), self.surface.height());
            let (content, scale, theme) = (&self.content, desktop.scale(), themes.active());
            damage::paint_parts(&mut self.surface, area.rects(), |surface| {
                content.render(surface, scale, theme);
            });
            let Some(rect) = damage_in(self.pane.mode(), area.bounds()) else {
                self.owed = Repaint::clean();
                return Ok(());
            };
            match self.pane.present(client, &self.surface, rect) {
                Ok(()) => {
                    self.owed = Repaint::clean();
                    Ok(())
                }
                Err(err) => {
                    self.owed = Repaint::Whole;
                    Err(err)
                }
            }
        }

        fn close(self, client: &mut WindowClient<app::RtWindowTransport>) {
            let _ = self.pane.close(client);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one-time wiring of the window, the four workers and the event loop"
    )]
    fn main() -> i32 {
        let _ = tairix_rt::latency_watch(DEFAULT_FRAME_BUDGET_NS);
        let mut window = AppWindow::new();
        let (desktop, themes) = match app::bring_up_desktop(window.client()) {
            Ok(pair) => pair,
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };
        let (width, height) = desktop.window_size(WIN_WIDTH, WIN_HEIGHT);
        let mode = app::mode_for(width, height);
        let binding = match app::bind_event_mailbox() {
            Ok(binding) => binding,
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };
        let event_endpoint = binding.endpoint();
        let set = binding.set();

        let (doorbell, mut discovery_notice) = doorbell(set);
        let open_session = Arc::new(OpenSession::default());
        let (reader, namer, threaded) = match start_workers(
            set,
            doorbell.as_ref().map_or(0, PrivatePort::id),
            open_session.clone(),
        ) {
            Ok(workers) => workers,
            Err(code) => return code,
        };
        // A lookup makes many blocking calls, which only a thread of its own
        // may make, as a collect does; a read of the network stays inline.
        let collect = Collect::start(doorbell.is_some(), threaded.reader);
        if doorbell.is_some() && !threaded.reader {
            discovery_notice = Some(String::from(
                "Service discovery is off: it needs a thread of its own",
            ));
        }
        let naming_notice = (!threaded.namer)
            .then(|| String::from("Hosts are not named: naming needs a thread of its own"));
        let (prober, no_prober) = match start_prober(set) {
            Ok(prober) => (Some(prober), None),
            Err(why) => (None, Some(why)),
        };
        let (settings, unreadable_choice) = load_settings();
        let publisher = Arc::new(tairix_appdata::publish_worker(Opening::Bare));
        app::start_worker(APP_NAME, &publisher, set, PUBLISH_TOKEN, "settings");
        let _reader_guard = WorkerGuard::new(&reader);
        let _namer_guard = WorkerGuard::new(&namer);
        let _prober_guard = prober.as_ref().map(WorkerGuard::new);
        let _publisher_guard = WorkerGuard::new(&publisher);

        declare_app_bar(window.client(), event_endpoint);
        let canvas = Rect::new(0, 0, mode.width_px, mode.height_px);
        let view = MapView::new(canvas, themes.active().motion());
        let mut state = NetMap {
            window,
            desktop,
            themes,
            view,
            inventory: Inventory::new(),
            mode,
            loaded: false,
            read_notices: Vec::new(),
            discovery_notice,
            naming_notice,
            no_prober,
            probe_refused: None,
            unreadable_choice,
            survey: Survey::default(),
            menu: None,
            tip: DeclaredTip::new(),
            choice: Publication::new(settings),
            settings: None,
            event_endpoint,
            first_window: None,
        };
        // The map was started to be looked at, so a first window that will
        // not open leaves it nothing to be; later ones are a click on its slot.
        if let Err(code) = state.open(event_endpoint) {
            return code;
        }
        let Some(server) = state.window.client().session() else {
            return app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                "the desktop did not identify itself",
            );
        };

        let deadlines = Deadlines::default();
        let desktop_moved = Cell::new(false);
        let rung = Cell::new(false);
        let events = WindowEvents::new(RtEventSource {
            mailbox: EventMailbox::new(event_endpoint, server),
            set,
            reader: &reader,
            namer: &namer,
            prober: prober.as_deref(),
            publisher: &publisher,
            doorbell: doorbell.as_ref(),
            open_session: &open_session,
            deadlines: &deadlines,
            desktop_moved: &desktop_moved,
            rung: &rung,
        });
        let code = run(
            &mut state,
            &Workers {
                reader: &reader,
                namer: &namer,
                prober: prober.as_deref(),
                publisher: &publisher,
                collect,
                naming: threaded.namer,
            },
            event_endpoint,
            &deadlines,
            &desktop_moved,
            &rung,
            events,
        );
        // The last posture chosen is seen out, not dropped with the worker.
        let mut refusals = Vec::new();
        tairix_appdata::see_out_published(&*publisher, &mut state.choice, &mut refusals);
        for refusal in refusals {
            app::report(APP_NAME, refusal);
        }
        code
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
