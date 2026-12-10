//! The `Run` entry-point binary of the time service, installed at
//! `/System/Services/timed.app/Run` (`plans/TIMESYNC.md` TS-2).
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the Rust
//! userland runtime `tairix-rt` — never the C ABI. `tairix-rt` provides
//! `_start`, the per-process stack canary, the panic handler, the
//! `#[global_allocator]`, the wall-clock and monotonic syscall wrappers, the
//! datagram socket and wait-set reactor, and the file reads and writes the
//! persisted record goes through; `tairix_rt::entry!` names this program's
//! `main`.
//!
//! # The reactor
//!
//! One wait-set over the delivery port the network stack posts this service's
//! datagrams to, the settings service's notice that the configuration moved,
//! the network stack's notice that an interface or what its leases name
//! moved, and the mount table's notice until the record's volume is served,
//! armed with the timeout the earliest of the engine's deadline and any
//! reading due again implies. The loop parks; it never polls. Each wake takes
//! the readings `tairix_timed::Reactor` asks for, in its order, hands the
//! service the datagrams the stack delivered meanwhile, each with the stack's
//! receive stamp, and carries out what the reactor decides. With nothing due
//! the service parks while a notice it watches could still change what it
//! asks, and otherwise exits rather than hold a task and a bound port doing
//! nothing.
//!
//! # Where the servers come from
//!
//! The three tiers of `tairix_timesync::select_servers`: the operator's
//! `time.servers`, else what DHCP offers now, else the built-in fallback. The
//! service starts before either of the first two is knowable, so it starts on
//! the fallback and follows both on their notices, asking whatever they select
//! and changing the servers in use only when that selection changes. Every
//! reading the information service answers is bounded, so a stalled one
//! costs a wake its answer, never the service.
//!
//! # Two roles, one binary
//!
//! Started with the sandbox worker argument, this binary *is* the
//! capability-less NTP evaluation worker (`tairix_sandbox::rt`); started
//! normally it is the service. That is the seam's canonical shape: the parent
//! spawns its own binary through the kernel's sandbox spawn mode, so the
//! worker holds two pipe ends and nothing else.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
// Compiled only for the freestanding service binary, which links the optional
// `tairix-rt` runtime through the default `program` feature. Host tooling
// builds only this crate's *library*, so this module (and `tairix-rt`) never
// enter that build.
#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::vec;
    use alloc::vec::Vec;

    use tairix_abi::driver_store::SystemConfigFile;
    use tairix_abi::net::{SocketAddr, SocketDatagram, SocketDelivery, SocketId};
    use tairix_abi::net_ipc::{ip_from_parts, NetAddrFamily};
    use tairix_abi::rtc_ipc::{self, RtcOp, RtcReading, RTC_ENDPOINT};
    use tairix_abi::time::{Duration64, Time64, NANOS_PER_SEC_U64, NO_TIMEOUT_NS};
    use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
    use tairix_abi::{Errno, NoticeTopic, WallClockReading, WallTimeState, MAX_TIME_SERVERS};
    use tairix_log::{Event, EventId, Level};
    use tairix_net::addr::IpAddr;
    use tairix_net::ntp::PORT;
    use tairix_procinfo::{BoundedTransport, ConfigReading, ListError, WalkStep, ANSWER_WITHIN_NS};
    use tairix_resolver::RtDnsTransport;
    use tairix_rng::{FastRng, RandU64};
    use tairix_rt::{LogSink, PrivatePort, WaitSet};
    use tairix_sandbox::host::ParserSandbox;
    use tairix_sandbox::rt::{worker_role, RtLauncher};
    use tairix_sandbox::timesync::TimeSyncService;
    use tairix_sysconfig::MAX_CONFIG_LEN;
    use tairix_timed::{
        Clock, NetworkTime, Reactor, Reading, RecordStore, Retune, RtcSource, Timed, TimedConfig,
        Transport, Unstarted, Watching, Woken,
    };
    use tairix_timesync::events::{
        CONFIG_REFUSED, NOTICE_NOT_FOLLOWED, SERVICE_UNAVAILABLE, TIMED_RANGE_START,
    };
    use tairix_timesync::{ServerSelection, SyncRecord, TimeServer, RECORD_LEN, RECORD_PATH};

    /// Exit code when the service cannot serve: its reactor could not be
    /// armed, or the kernel CSPRNG cannot key its nonces. The reason is
    /// recorded first; the service exits rather than degrading into a poll or
    /// a predictable nonce, and PID 1 relaunches it.
    const EXIT_UNAVAILABLE: i32 = 70;

    /// Delivery-port mailbox depth. One request is in flight at a time, but a
    /// late reply from a previous transaction can still be arriving; this
    /// headroom lets a few queue rather than back-pressure the stack.
    const DELIVER_CAPACITY: usize = 8;

    /// Wait-set token for the delivery port.
    const DELIVER_TOKEN: u64 = 1;

    /// Wait-set token for the configuration's notice.
    const CONFIG_TOKEN: u64 = 2;

    /// Wait-set token for the mount table's notice, watched only until the
    /// record's volume is served.
    const MOUNTS_TOKEN: u64 = 3;

    /// Wait-set token for the network stack's notice.
    const NETWORK_TOKEN: u64 = 4;

    /// How long the clock chip's driver has to answer one call: a wedged
    /// driver costs the boot its chip reading, never the service.
    const RTC_CALL_WITHIN_NS: u64 = NANOS_PER_SEC_U64;

    /// The audit sink every record is written through.
    static LOG_SINK: LogSink = LogSink;

    /// The production [`Clock`]: the kernel's monotonic and wall clocks.
    struct RtClock;

    impl Clock for RtClock {
        fn monotonic(&self) -> Duration64 {
            Duration64::from_nanos(tairix_rt::clock_get())
        }

        fn wall(&self) -> Result<WallClockReading, Errno> {
            tairix_rt::wall_time().map_err(Errno::from_syscall)
        }

        fn set_wall(&self, time: Time64, state: WallTimeState) -> Result<(), Errno> {
            let ret = tairix_rt::wall_time_set(time, state);
            if ret < 0 {
                Err(Errno::from_syscall(ret))
            } else {
                Ok(())
            }
        }
    }

    /// The production [`RtcSource`]: the board's clock chip, reached through
    /// the autoloaded RTC driver's well-known call endpoint.
    ///
    /// A board with no clock chip has no driver serving the endpoint, so the
    /// call fails `NotFound` and the engine's bounded ladder decides how long
    /// to keep looking. Every refusal is typed and in-band; nothing here
    /// retries on the spot.
    struct RtRtc;

    impl RtRtc {
        /// Issue one request and return the framed reply bytes.
        fn call(op: RtcOp, time: Time64, reply: &mut [u8]) -> Result<usize, Errno> {
            let mut request = [0u8; rtc_ipc::REQUEST_LEN];
            rtc_ipc::encode_request(&mut request, op, time)?;
            tairix_rt::call_within(RTC_ENDPOINT, &request, reply, RTC_CALL_WITHIN_NS)
        }
    }

    impl RtcSource for RtRtc {
        fn read(&mut self) -> Result<RtcReading, Errno> {
            let mut reply = [0u8; rtc_ipc::REPLY_LEN];
            let n = Self::call(RtcOp::Read, Time64::UNIX_EPOCH, &mut reply)?;
            rtc_ipc::decode_reading(&reply[..n])
        }

        fn set(&mut self, time: Time64) -> Result<(), Errno> {
            let mut reply = [0u8; rtc_ipc::REPLY_LEN];
            let n = Self::call(RtcOp::Set, time, &mut reply)?;
            rtc_ipc::decode_ack(&reply[..n])
        }
    }

    /// The production [`RecordStore`]: the fixed-length document under
    /// `/System/Settings/Time`, one of the two writable paths beneath the
    /// read-only `/System`.
    struct RtRecordStore;

    impl RecordStore for RtRecordStore {
        fn read(&self) -> Result<Option<Vec<u8>>, Errno> {
            // One byte past the record's length is read, so a longer document
            // is refused by the record's own length check rather than read as
            // its first bytes.
            match tairix_rt::read_path_to_end(RECORD_PATH.as_bytes(), RECORD_LEN) {
                Ok(bytes) => Ok(Some(bytes)),
                // A machine that has never synchronised has no record; that
                // is the normal first-boot case, not a failure.
                Err(ret) if Errno::from_syscall(ret) == Errno::NotFound => Ok(None),
                Err(ret) => Err(Errno::from_syscall(ret)),
            }
        }

        fn write(&self, bytes: &[u8]) -> Result<(), Errno> {
            // The directory is absent only on a volume laid out before this
            // service existed, so it is created only when found missing: an
            // unconditional attempt under the system-owned `/System/Settings`
            // would be refused, and audited, on every sync.
            tairix_rt::replace_file(
                RECORD_PATH,
                bytes,
                tairix_rt::ParentDir::CreatedIfMissing,
                tairix_abi::fs::FS_NEW_FILE_MODE,
            )
        }
    }

    /// The production [`Transport`]: a UDP datagram socket per address family,
    /// with each configured server's name resolved once and cached.
    ///
    /// Resolution is lazy and per-server rather than a start-up sweep: a
    /// machine whose network comes up after this service does would otherwise
    /// have resolved nothing and never retried. A name that does not resolve
    /// yet simply fails the send, and the engine's own timeout and bounded
    /// backoff pace the next attempt.
    ///
    /// The stub-resolver transport is opened lazily too, and only for a server
    /// that is *not* an address literal: a machine configured with literals
    /// never binds a resolver delivery port or a wait-set it would not use.
    struct RtTransport {
        servers: Vec<ServerEntry>,
        dns: Option<RtDnsTransport>,
        /// The process-private port the stack delivers replies to.
        deliver: u64,
        v4: Option<SocketId>,
        v6: Option<SocketId>,
    }

    /// One selected server: its spelling and, once known, its address.
    struct ServerEntry {
        name: Vec<u8>,
        address: Option<IpAddr>,
    }

    impl RtTransport {
        /// Build the transport over the selected servers.
        ///
        /// A network-supplied server arrives as an address and is entered
        /// already resolved, so a machine whose only DNS advice would have
        /// come from the same lease never needs a resolver to keep time.
        fn new(servers: &[TimeServer], deliver: u64) -> Self {
            let servers = servers
                .iter()
                .take(MAX_TIME_SERVERS)
                .map(|server| ServerEntry {
                    name: server.name.as_bytes().to_vec(),
                    address: server.address,
                })
                .collect();
            Self {
                servers,
                dns: None,
                deliver,
                v4: None,
                v6: None,
            }
        }

        /// The address of the server at `index`, resolving and caching it on
        /// first use.
        fn address_of(&mut self, index: u8) -> Option<IpAddr> {
            let entry = self.servers.get(usize::from(index))?;
            if let Some(address) = entry.address {
                return Some(address);
            }
            let name = core::str::from_utf8(&entry.name).ok()?;
            // An address literal is answered by the one shared spelling
            // policy without a resolver at all, which is what lets a machine
            // with no DNS configured still keep time.
            let resolved = if let Some(address) = tairix_resolver::literal_address(name, None) {
                address
            } else {
                if self.dns.is_none() {
                    self.dns = RtDnsTransport::open().ok();
                }
                self.dns.as_mut()?.host_address(name, None)?
            };
            self.servers.get_mut(usize::from(index))?.address = Some(resolved);
            Some(resolved)
        }

        /// The datagram socket for `family`, opened on first use with a
        /// CSPRNG-drawn ephemeral source port and cached thereafter.
        fn socket_for(&mut self, family: NetAddrFamily) -> Result<SocketId, Errno> {
            let cached = match family {
                NetAddrFamily::V4 => &mut self.v4,
                NetAddrFamily::V6 => &mut self.v6,
            };
            if let Some(socket) = *cached {
                return Ok(socket);
            }
            let socket = tairix_rt::net::socket(family, self.deliver)?;
            // A local port of 0 asks the stack for a CSPRNG-drawn ephemeral
            // port, widening an off-path spoofer's search space beyond the
            // nonce alone.
            let local = SocketAddr {
                family,
                addr: [0u8; 16],
                port: 0,
            };
            tairix_rt::net::bind(socket, local)?;
            *cached = Some(socket);
            Ok(socket)
        }
    }

    impl Transport for RtTransport {
        type Route = (SocketId, SocketAddr);

        fn route(&mut self, index: u8) -> Result<Self::Route, Errno> {
            let address = self.address_of(index).ok_or(Errno::NetworkUnreachable)?;
            let (family, addr) = tairix_abi::net_ipc::address_parts(address);
            let socket = self.socket_for(family)?;
            let dest = SocketAddr {
                family,
                addr,
                port: PORT,
            };
            Ok((socket, dest))
        }

        fn send(&mut self, &(socket, dest): &Self::Route, packet: &[u8]) -> Result<(), Errno> {
            tairix_rt::net::send(socket, Some(dest), None, packet)
        }
    }

    impl Drop for RtTransport {
        fn drop(&mut self) {
            // Best-effort teardown so the ephemeral ports do not linger.
            if let Some(socket) = self.v4.take() {
                let _ = tairix_rt::net::close(socket);
            }
            if let Some(socket) = self.v6.take() {
                let _ = tairix_rt::net::close(socket);
            }
        }
    }

    /// Record a start-up or reactor outcome.
    fn record(id: EventId, level: Level, message: &str) {
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level,
                id,
                message,
                fields: &[],
            },
        );
    }

    /// Read the network time servers this host's DHCP clients learned, over
    /// the ungated system-information query `sysinfod` fronts.
    ///
    /// Advice, not authority: the answer is a set of addresses to *ask*, and
    /// every sample one returns is still nonce-gated and plausibility-checked
    /// before the clock moves.
    fn offered_time_servers() -> Result<Vec<IpAddr>, Errno> {
        let transport = BoundedTransport {
            within_ns: ANSWER_WITHIN_NS,
        };
        let mut servers = Vec::new();
        // A selection takes no more than this many, so no later page is read.
        tairix_procinfo::for_each_time_server(&transport, |record| {
            servers.push(ip_from_parts(record.family, record.addr));
            Ok(if servers.len() < MAX_TIME_SERVERS {
                WalkStep::Continue
            } else {
                WalkStep::Stop
            })
        })
        .map_err(ListError::errno)?;
        Ok(servers)
    }

    /// Read the machine configuration as it stands, under this service's own
    /// filesystem authority, so no relay stands between the operator's
    /// servers and the clock.
    fn read_config() -> ConfigReading {
        let document = SystemConfigFile::System
            .read_effective(|path| tairix_rt::read_document(path.as_bytes(), MAX_CONFIG_LEN));
        tairix_procinfo::config_reading_of(
            document.as_ref().map(Option::as_deref).map_err(|&err| err),
        )
    }

    /// Watch `topic`'s notice under `token`, answering whether it is watched;
    /// one that is not is recorded, since what it announces then waits for a
    /// restart.
    fn watch(set: &WaitSet, topic: NoticeTopic, token: u64, name: &str) -> bool {
        let Err(err) = set.add(
            WaitSourceKind::SystemNotice,
            u64::from(topic.as_u32()),
            token,
        ) else {
            return true;
        };
        tairix_log::log(
            &LOG_SINK,
            &Event {
                level: Level::Warn,
                id: NOTICE_NOT_FOLLOWED,
                message: "timed: a notice it follows cannot be watched; what it announces applies when the service restarts",
                fields: &[
                    tairix_log::Field {
                        key: "topic",
                        value: tairix_abi::FieldValue::Str(name),
                    },
                    tairix_log::Field {
                        key: "error",
                        value: tairix_abi::FieldValue::Error(err),
                    },
                ],
            },
        );
        false
    }

    /// Stop following the mount table, once the record's volume is served.
    fn leave_mounts(set: &WaitSet) {
        let _ = tairix_rt::waitset_ctl(
            set.handle(),
            WaitSetOp::Del,
            WaitSourceKind::SystemNotice,
            u64::from(NoticeTopic::Mounts.as_u32()),
            MOUNTS_TOKEN,
        );
    }

    /// The running service.
    type Service = Timed<RtClock, RtRecordStore, RtTransport, RtLauncher, LogSink, RtRtc>;

    /// Take every reading `reactor` asks for, in its order, answering the
    /// record the first time its volume is served. Each reading is judged by
    /// the clock as it stands once the reading is in, since any of them may
    /// have waited.
    fn take_readings(reactor: &mut Reactor, set: &WaitSet) -> Option<SyncRecord> {
        let mut stored = None;
        while let Some(reading) = reactor.next_reading(tairix_rt::clock_get()) {
            match reading {
                Reading::Record => {
                    stored = reactor.take_record(RtRecordStore.read());
                    if stored.is_some() {
                        leave_mounts(set);
                    }
                }
                Reading::Configuration => {
                    let reading = read_config();
                    if reactor.take_config(tairix_rt::clock_get(), reading) {
                        record(
                            CONFIG_REFUSED,
                            Level::Warn,
                            "timed: the machine configuration could not be read or understood; the settings in use stand",
                        );
                    }
                }
                Reading::Offer => {
                    let offer = offered_time_servers();
                    reactor.take_offer(tairix_rt::clock_get(), offer);
                }
            }
        }
        stored
    }

    /// Make the change `retune` asks of `service`.
    fn retune_service(service: &mut Service, retune: Retune, deliver: u64, rng: &mut FastRng) {
        match retune {
            Retune::Keep => {}
            Retune::Off => service.replace_network(None),
            Retune::Select { selection, refresh } => service.replace_network(Some(network_time(
                selection,
                refresh,
                deliver,
                rng.next_u64(),
            ))),
            Retune::Refresh(refresh) => service.set_refresh(refresh),
        }
    }

    /// Hand `service` the datagrams the stack delivered to `deliver`, each
    /// with the stack's receive stamp, at most a mailbox's worth a wake so a
    /// flood cannot hold the loop; the receive discards any other sender's
    /// post.
    fn drain_datagrams(service: &mut Service, deliver: u64, scratch: &mut [u8]) {
        for _ in 0..DELIVER_CAPACITY {
            let Ok(delivery) = tairix_rt::net::recv(deliver, scratch) else {
                return;
            };
            // Its sockets join no group, so a link edge never arrives; were
            // one to, it carries nothing for the clock.
            if let SocketDelivery::Datagram(datagram) = delivery {
                service.on_datagram(datagram.received_at, datagram.payload);
            }
        }
    }

    /// The network half over `selection`, sending from `deliver`.
    fn network_time(
        selection: ServerSelection,
        refresh: Duration64,
        deliver: u64,
        entropy: u64,
    ) -> NetworkTime<RtTransport> {
        NetworkTime {
            transport: RtTransport::new(&selection.servers, deliver),
            selection,
            refresh,
            entropy,
        }
    }

    /// Widen a non-negative monotonic [`Duration64`] to the `u64` nanosecond
    /// count the wait-set and clock syscalls speak.
    fn nanos(span: Duration64) -> u64 {
        span.saturating_total_nanos()
    }

    /// Bind the delivery port and arm the reactor's wait-set over it,
    /// returning the set and the port.
    ///
    /// [`None`] once the failure has been recorded: the service exits rather
    /// than degrading into a poll, and PID 1 relaunches it.
    fn arm_reactor() -> Option<(WaitSet, PrivatePort)> {
        let Ok(deliver) = PrivatePort::bind(SocketDatagram::MAX_WIRE_LEN, DELIVER_CAPACITY) else {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "timed: the delivery port could not be bound",
            );
            return None;
        };
        let Ok(set) = WaitSet::create() else {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "timed: the reactor wait-set could not be created",
            );
            return None;
        };
        if set
            .add(WaitSourceKind::Port, deliver.id(), DELIVER_TOKEN)
            .is_err()
        {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "timed: the reactor wait-set could not be armed",
            );
            return None;
        }
        Some((set, deliver))
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime
    /// is set up and routes its return value through the `exit` syscall.
    fn main() -> i32 {
        // The worker role first, before any other argument handling: a worker
        // never behaves as the service.
        if worker_role() {
            return tairix_sandbox::rt::serve_stdio(&mut TimeSyncService).exit_code();
        }

        // Every nonce and jitter draw comes from this generator, keyed from
        // the kernel CSPRNG — never a counter or a clock reading, which would
        // hand an off-path attacker a predictable target.
        let Ok(mut rng) = <FastRng>::keyed_by(tairix_rt::random_fill) else {
            record(
                SERVICE_UNAVAILABLE,
                Level::Warn,
                "timed: the kernel random source cannot key the request nonces",
            );
            return EXIT_UNAVAILABLE;
        };
        let Some((set, deliver)) = arm_reactor() else {
            return EXIT_UNAVAILABLE;
        };

        // Watched before anything is read, so no move falls between the two.
        let mut reactor = Reactor::new(Watching {
            configuration: watch(
                &set,
                NoticeTopic::Configuration,
                CONFIG_TOKEN,
                "configuration",
            ),
            mounts: watch(&set, NoticeTopic::Mounts, MOUNTS_TOKEN, "mounts"),
            network: watch(&set, NoticeTopic::Network, NETWORK_TOKEN, "network"),
        });
        let unstarted = Unstarted::new(TimedConfig {
            clock: RtClock,
            store: RtRecordStore,
            sandbox: ParserSandbox::new(
                RtLauncher::own_binary(tairix_sandbox::WorkerMemory::Messages),
                LOG_SINK,
            ),
            sink: LOG_SINK,
            rtc: RtRtc,
        });
        // Started at once from whatever is knowable now — at start-up usually
        // neither the store nor a lease, so the defaults and the built-in
        // fallback, which is what makes waiting on the boot unnecessary.
        let stored = take_readings(&mut reactor, &set);
        let network = match reactor.retune(tairix_rt::clock_get()) {
            Retune::Select { selection, refresh } => Some(network_time(
                selection,
                refresh,
                deliver.id(),
                rng.next_u64(),
            )),
            Retune::Keep | Retune::Off | Retune::Refresh(_) => None,
        };
        let mut service = unstarted.start(stored.unwrap_or(SyncRecord::EMPTY), network);

        let mut scratch = vec![0u8; SocketDatagram::MAX_WIRE_LEN];
        let mut token = 0u64;
        loop {
            let now = tairix_rt::clock_get();
            let due = service
                .next_deadline()
                .map(nanos)
                .into_iter()
                .chain(reactor.next_at())
                .min();
            let timeout = match due {
                Some(at) => at.saturating_sub(now),
                None if reactor.can_change() => NO_TIMEOUT_NS,
                // Nothing is due and nothing can change. Exit rather than hold
                // a task and a bound delivery port for the rest of the boot
                // doing nothing; a restart picks a later configuration up, and
                // PID 1 audits the exit.
                None => return 0,
            };
            let waited = tairix_rt::waitset_wait(set.handle(), timeout, &mut token);
            if waited != 0 && Errno::from_syscall(waited) != Errno::TimedOut {
                // A dead wait-set would degrade the loop into a busy poll;
                // exit fail-loud instead and let PID 1 relaunch the service.
                record(
                    SERVICE_UNAVAILABLE,
                    Level::Warn,
                    "timed: the reactor wait-set failed",
                );
                return EXIT_UNAVAILABLE;
            }
            reactor.woken(match (waited, token) {
                (0, CONFIG_TOKEN) => Woken::Configuration,
                (0, MOUNTS_TOKEN) => Woken::Mounts,
                (0, NETWORK_TOKEN) => Woken::Network,
                _ => Woken::Other,
            });
            let stored = take_readings(&mut reactor, &set);
            // After the readings, so a reply that came in while they waited
            // is judged before a replacement or a timeout ends its
            // transaction.
            drain_datagrams(&mut service, deliver.id(), &mut scratch);
            let now = tairix_rt::clock_get();
            let retune = reactor.retune(now);
            retune_service(&mut service, retune, deliver.id(), &mut rng);
            // After the retune, so only the network half that stands decides
            // again from the record.
            if let Some(stored) = stored {
                service.store_reachable(stored, rng.next_u64());
            }
            service.poll(Duration64::from_nanos(now), rng.next_u64());
        }
    }

    // Touch the reserved-range constant so the audit range this service owns
    // is linked into the program that emits it.
    const _: u32 = TIMED_RANGE_START;

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program's real
// entry — the freestanding `tairix-rt` `_start` path — is not compiled, so
// this inert `main` keeps the crate building under the host tooling. It
// performs no I/O; the engine and the sandboxed evaluation are host-tested in
// their own modules and the whole path is exercised by the QEMU vertical.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
