//! The `Run` binary of the cooling service, installed at
//! `/System/Services/thermald.app/Run`.
//!
//! It serves the ungated `thermal-v1` status, reads the machine
//! configuration's `cooling.fan.*` keys again whenever the settings service
//! announces the configuration moved, and re-reads the hardware tree whenever
//! its generation moves, driving
//! [`Thermald`](tairix_thermald::Thermald) from each. Its wait set observes
//! those, the worker the configuration is read on, and the deadline the
//! service states; a call to a driver parks on a second set, observing only
//! that call's reply, for at most the call's own deadline. On the host it is
//! an inert stub.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::sync::Arc;
    use alloc::vec::Vec;

    use tairix_abi::driver::gpio::{
        decode_lines, decode_status, HeaderRequest, LineTable, Polarity, HEADER_MAX_REPLY,
        HEADER_REQUEST_LEN,
    };
    use tairix_abi::driver::thermal::{
        decode_reading, encode_read, Millicelsius, SENSOR_REPLY_LEN, SENSOR_REQUEST_LEN,
    };
    use tairix_abi::hwtree::{snapshot_nodes, HW_TREE_READ_START};
    use tairix_abi::thermal_ipc::{
        encode_status, FanPolicy, ThermalRequest, THERMAL_ENDPOINT, THERMAL_MAX_REPLY,
        THERMAL_REQUEST_LEN,
    };
    use tairix_abi::time::NO_TIMEOUT_NS;
    use tairix_abi::waitset::WaitSourceKind;
    use tairix_abi::{Errno, FieldValue, NoticeTopic};
    use tairix_caps::CapabilitySet;
    use tairix_log::{EventId, Field, Level};
    use tairix_procinfo::{ConfigFollower, ConfigReading};
    use tairix_rt::sync::WorkerWake;
    use tairix_rt::work::Worker;
    use tairix_rt::{LogSink, WaitSet};
    use tairix_sysconfig::SystemConfig;
    use tairix_thermald::{Entry, Inventory, Journal, Machine, Thermald};
    use tairix_util::fallible::read_snapshot;

    const ENDPOINT_TOKEN: u64 = 0;
    const CONFIG_TOKEN: u64 = 1;
    const TREE_TOKEN: u64 = 2;
    const CONFIG_READ_TOKEN: u64 = 3;

    /// Status calls one caller may hold at once; each is answered before the
    /// next.
    const ENDPOINT_DEPTH: usize = 8;

    /// Status calls one wake answers before returning to the wait set, so a
    /// flood cannot hold the fan's sample back.
    const CALLS_PER_WAKE: usize = 8;

    /// How long a sensor or the header has to answer one call: a wedged
    /// sensor costs the fan a reading, which runs it, and a wedged header a
    /// call asked again later, never the service.
    const CALL_DEADLINE_NS: u64 = 250_000_000;

    const EVENT_READY: EventId = EventId(32_000);
    const EVENT_CLAIMED: EventId = EventId(32_001);
    const EVENT_RELEASED: EventId = EventId(32_002);
    const EVENT_SWITCHED: EventId = EventId(32_003);
    const EVENT_FAULT: EventId = EventId(32_004);
    const EVENT_RECOVERED: EventId = EventId(32_005);
    const EVENT_CONFIG_REFUSED: EventId = EventId(32_006);
    const EVENT_CONFIG_UNWATCHED: EventId = EventId(32_007);
    const EVENT_TREE_UNREAD: EventId = EventId(32_008);
    const EVENT_UNAVAILABLE: EventId = EventId(32_009);
    const EVENT_LOST: EventId = EventId(32_010);
    const EVENT_CONFIG_UNTHREADED: EventId = EventId(32_011);

    /// Reads the machine configuration off the loop: the read waits on the
    /// volume holding the store, which the fan's sample may not wait on.
    type ConfigDesk = Worker<(), (), ConfigReading>;

    /// The status a service that cannot run ends with.
    const EXIT_UNAVAILABLE: i32 = 1;

    fn main() -> i32 {
        let Some(set) = serving() else {
            record(
                EVENT_UNAVAILABLE,
                Level::Error,
                "thermald: the endpoint or its wait set could not be made",
                &[],
            );
            return EXIT_UNAVAILABLE;
        };
        let mut machine = RtMachine;
        let mut journal = LogJournal;
        let mut service = Thermald::default();
        let mut tree = Vec::new();
        // Watched before it is read, so no move falls between the two.
        let configuration = u64::from(NoticeTopic::Configuration.as_u32());
        if let Err(err) = set.add(WaitSourceKind::SystemNotice, configuration, CONFIG_TOKEN) {
            record(
                EVENT_CONFIG_UNWATCHED,
                Level::Warn,
                "thermald: the configuration's notice cannot be watched; a change to it applies when the service restarts",
                &[error_field(err)],
            );
        }
        if let Some(inventory) = inventory(&mut tree) {
            service.inventory_changed(inventory, &mut machine, &mut journal);
        }
        let desk = config_desk(&set);
        let mut config = ConfigFollower::new(|config: &SystemConfig| config.cooling_fan);
        ask_policy(&desk, &mut config, &mut service, &mut machine, &mut journal);
        record(EVENT_READY, Level::Info, "thermald: serving", &[]);
        let mut token = 0u64;
        loop {
            let now = machine.now_us();
            let service_ns = service
                .deadline_us()
                .map(|due| due.saturating_sub(now).saturating_mul(1_000));
            let retry_ns = config
                .retry_at()
                .map(|at| at.saturating_sub(tairix_rt::clock_get()));
            let timeout = service_ns
                .into_iter()
                .chain(retry_ns)
                .min()
                .unwrap_or(NO_TIMEOUT_NS);
            let waited = tairix_rt::waitset_wait(set.handle(), timeout, &mut token);
            if waited < 0 && Errno::from_syscall(waited) != Errno::TimedOut {
                // A dead wait set would degrade the loop into a busy poll.
                record(
                    EVENT_UNAVAILABLE,
                    Level::Error,
                    "thermald: the wait set failed",
                    &[],
                );
                return EXIT_UNAVAILABLE;
            }
            if waited == 0 {
                match token {
                    ENDPOINT_TOKEN => answer(&mut service, &mut machine),
                    CONFIG_TOKEN => {
                        ask_policy(&desk, &mut config, &mut service, &mut machine, &mut journal);
                    }
                    CONFIG_READ_TOKEN => {
                        desk.wake().drain();
                        if let Some(reading) = desk.collect() {
                            adopt_policy(
                                reading,
                                &mut config,
                                &mut service,
                                &mut machine,
                                &mut journal,
                            );
                        }
                    }
                    TREE_TOKEN => {
                        if let Some(inventory) = inventory(&mut tree) {
                            service.inventory_changed(inventory, &mut machine, &mut journal);
                        }
                    }
                    _ => {}
                }
            }
            if config
                .retry_at()
                .is_some_and(|at| at <= tairix_rt::clock_get())
            {
                ask_policy(&desk, &mut config, &mut service, &mut machine, &mut journal);
            }
            if service
                .deadline_us()
                .is_some_and(|due| due <= machine.now_us())
            {
                service.expired(&mut machine, &mut journal);
            }
        }
    }

    /// Bind the status endpoint and the wait set every wake arrives on.
    fn serving() -> Option<WaitSet> {
        let bound = tairix_rt::call_create(
            THERMAL_ENDPOINT,
            &CapabilitySet::empty(),
            &CapabilitySet::empty(),
            THERMAL_REQUEST_LEN,
            THERMAL_MAX_REPLY,
            ENDPOINT_DEPTH,
        );
        if bound != 0 {
            return None;
        }
        let set = WaitSet::create().ok()?;
        set.add(WaitSourceKind::Endpoint, THERMAL_ENDPOINT, ENDPOINT_TOKEN)
            .ok()?;
        set.add(WaitSourceKind::HardwareTree, 0, TREE_TOKEN).ok()?;
        Some(set)
    }

    /// The desk the configuration is read on, its wake watched by `set`.
    /// Unthreaded, or with no wake to bring its answers, it reads on the loop:
    /// slower, never wrong.
    fn config_desk(set: &WaitSet) -> Arc<ConfigDesk> {
        let desk = Arc::new(ConfigDesk::new(read_config, (), WorkerWake::create()));
        let threaded = Worker::start(&desk).is_ok()
            && desk.wake().read_end().is_some_and(|fd| {
                set.add(WaitSourceKind::Stream, u64::from(fd), CONFIG_READ_TOKEN)
                    .is_ok()
            });
        if !threaded {
            desk.stop();
            record(
                EVENT_CONFIG_UNTHREADED,
                Level::Warn,
                "thermald: the machine configuration is read on the service's own thread",
                &[],
            );
        }
        desk
    }

    /// The desk's body: the configuration as it stands.
    fn read_config(_: &mut (), (): &mut ()) -> ConfigReading {
        tairix_procinfo::config_reading()
    }

    /// Ask for the configuration, adopting it at once where the desk read it
    /// on this thread.
    fn ask_policy(
        desk: &ConfigDesk,
        config: &mut ConfigFollower<FanPolicy>,
        service: &mut Thermald,
        machine: &mut RtMachine,
        journal: &mut LogJournal,
    ) {
        if desk.submit(()) {
            if let Some(reading) = desk.collect() {
                adopt_policy(reading, config, service, machine, journal);
            }
        }
    }

    /// Apply the fan policy `reading` states, when it moved the one `config`
    /// holds in force; a run of readings that fail is stated once, and the
    /// policy in use stands.
    fn adopt_policy(
        reading: ConfigReading,
        config: &mut ConfigFollower<FanPolicy>,
        service: &mut Thermald,
        machine: &mut RtMachine,
        journal: &mut LogJournal,
    ) {
        if let Some(&policy) = config.take(tairix_rt::clock_get(), reading) {
            service.policy_changed(policy, machine, journal);
        }
        if config.refusal_began() {
            record(
                EVENT_CONFIG_REFUSED,
                Level::Warn,
                "thermald: the machine configuration could not be read or understood; the fan policy in use stands",
                &[],
            );
        }
    }

    /// What the hardware tree holds now, read into `buffer`.
    fn inventory(buffer: &mut Vec<u8>) -> Option<Inventory> {
        let read = read_snapshot(buffer, HW_TREE_READ_START, |into| {
            tairix_rt::hw_tree_read(into).map_err(Errno::from_syscall)
        });
        let held = read.and_then(|len| {
            let nodes = snapshot_nodes(buffer.get(..len).unwrap_or_default());
            Inventory::of(nodes.ok_or(Errno::BadMagic)?)
        });
        match held {
            Ok(inventory) => Some(inventory),
            Err(err) => {
                record(
                    EVENT_TREE_UNREAD,
                    Level::Warn,
                    "thermald: the hardware tree could not be read or held; what it held stands",
                    &[error_field(err)],
                );
                None
            }
        }
    }

    /// Answer the status calls queued, at most [`CALLS_PER_WAKE`].
    fn answer(service: &mut Thermald, machine: &mut RtMachine) {
        let mut request = [0u8; THERMAL_REQUEST_LEN];
        let mut reply = [0u8; THERMAL_MAX_REPLY];
        for _ in 0..CALLS_PER_WAKE {
            let Ok(Some(call)) = tairix_rt::call_recv_ready(THERMAL_ENDPOINT, &mut request) else {
                return;
            };
            let status = ThermalRequest::decode(request.get(..call.len).unwrap_or_default())
                .map(|ThermalRequest::Status| service.status(machine));
            // A reply that cannot be framed goes out empty, which the caller
            // decodes as a refusal.
            let len = encode_status(&mut reply, status.as_ref().map_err(|err| *err)).unwrap_or(0);
            // A caller that ended before its answer has nobody left to tell.
            let _ = tairix_rt::call_reply(THERMAL_ENDPOINT, call.ticket, &reply[..len]);
        }
    }

    /// The sensors and the header, over their channels.
    struct RtMachine;

    impl RtMachine {
        /// Call `endpoint`, its answer in `reply` within [`CALL_DEADLINE_NS`].
        fn call(endpoint: u64, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            tairix_rt::call_within(endpoint, request, reply, CALL_DEADLINE_NS)
        }

        fn header(endpoint: u64, request: HeaderRequest, reply: &mut [u8]) -> Result<usize, Errno> {
            let mut frame = [0u8; HEADER_REQUEST_LEN];
            request.encode(&mut frame)?;
            Self::call(endpoint, &frame, reply)
        }

        fn change(endpoint: u64, request: HeaderRequest) -> Result<(), Errno> {
            let mut reply = [0u8; HEADER_MAX_REPLY];
            let len = Self::header(endpoint, request, &mut reply)?;
            decode_status(reply.get(..len).unwrap_or_default())
        }
    }

    impl Machine for RtMachine {
        fn read_sensor(&mut self, endpoint: u64) -> Result<Millicelsius, Errno> {
            let mut request = [0u8; SENSOR_REQUEST_LEN];
            encode_read(&mut request)?;
            let mut reply = [0u8; SENSOR_REPLY_LEN];
            let len = Self::call(endpoint, &request, &mut reply)?;
            decode_reading(reply.get(..len).unwrap_or_default())
        }

        fn claim(
            &mut self,
            endpoint: u64,
            line: u8,
            polarity: Polarity,
            asserted: bool,
        ) -> Result<(), Errno> {
            Self::change(
                endpoint,
                HeaderRequest::Claim {
                    line,
                    polarity,
                    asserted,
                },
            )
        }

        fn drive(&mut self, endpoint: u64, line: u8, asserted: bool) -> Result<(), Errno> {
            Self::change(endpoint, HeaderRequest::Drive { line, asserted })
        }

        fn release(&mut self, endpoint: u64, line: u8) -> Result<(), Errno> {
            Self::change(endpoint, HeaderRequest::Release { line })
        }

        fn lines(&mut self, endpoint: u64) -> Result<LineTable, Errno> {
            let mut reply = [0u8; HEADER_MAX_REPLY];
            let len = Self::header(endpoint, HeaderRequest::Lines, &mut reply)?;
            decode_lines(reply.get(..len).unwrap_or_default())
        }

        fn now_us(&self) -> u64 {
            tairix_rt::clock_get() / 1_000
        }
    }

    /// The fan's decisions, written to the system log.
    struct LogJournal;

    impl Journal for LogJournal {
        fn record(&mut self, entry: Entry) {
            let line_field = |line: u8| Field {
                key: "line",
                value: FieldValue::UnsignedInt(u64::from(line)),
            };
            match entry {
                Entry::Claimed { line } => record(
                    EVENT_CLAIMED,
                    Level::Info,
                    "thermald: the fan's line was taken",
                    &[line_field(line)],
                ),
                Entry::Released { line } => record(
                    EVENT_RELEASED,
                    Level::Info,
                    "thermald: the fan's line was given back",
                    &[line_field(line)],
                ),
                Entry::Lost { line, refusal } => record(
                    EVENT_LOST,
                    Level::Warn,
                    "thermald: the header no longer honours the fan's line; taking it again",
                    &[line_field(line), error_field(refusal)],
                ),
                Entry::Switched { running } => record(
                    EVENT_SWITCHED,
                    Level::Info,
                    if running {
                        "thermald: the fan was started"
                    } else {
                        "thermald: the fan was stopped"
                    },
                    &[],
                ),
                Entry::Fault { fault, refusal } => {
                    let fault = Field {
                        key: "fault",
                        value: FieldValue::UnsignedInt(fault as u64),
                    };
                    match refusal {
                        Some(err) => record(
                            EVENT_FAULT,
                            Level::Warn,
                            "thermald: the fan is not as its policy asks",
                            &[fault, error_field(err)],
                        ),
                        None => record(
                            EVENT_FAULT,
                            Level::Warn,
                            "thermald: the fan is not as its policy asks",
                            &[fault],
                        ),
                    }
                }
                Entry::Recovered => record(
                    EVENT_RECOVERED,
                    Level::Info,
                    "thermald: the fan is as its policy asks again",
                    &[],
                ),
            }
        }
    }

    fn error_field(err: Errno) -> Field<'static> {
        Field {
            key: "error",
            value: FieldValue::Error(err),
        }
    }

    fn record(id: EventId, level: Level, message: &'static str, fields: &[Field<'_>]) {
        tairix_log::log(
            &LogSink,
            &tairix_log::Event {
                level,
                id,
                message,
                fields,
            },
        );
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
