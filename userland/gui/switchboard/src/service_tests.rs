//! Unit tests for the run loop's body: the service samples, refreshes the
//! panel, and publishes every cycle, whether or not a window is open.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::net_ipc::{NetInterfaceStateRecord, NET_IF_MAX_ADDRS};
use tairix_abi::switchboard_ipc::{
    CommandSection, FrameReport, NetworkReport, OwnerBundleDir, SeatReport, SwitchboardCommand,
    SwitchboardRequest,
};
use tairix_abi::sysinfo::{ProcessRecord, ProcessState};
use tairix_abi::{CapabilityQuery, Errno, PowerAction, ProcId};
use tairix_procinfo::Transport;

use super::{CycleOutcome, Service, MAX_CONSECUTIVE_PUBLISH_FAILURES};
use crate::model::TASK_HISTORY_LEN;
use crate::publish::KEEPALIVE_NS;
use crate::sample::{DegradedField, Sampler, ScopeVerdicts};
use crate::test_host::{
    if_name, process_record, DeadTransport, NetStateTransport, ProcessListTransport, RecordingHost,
    DEFAULT_UID, NO_AUTHORITY, PROC_CONTROL_AUTHORITY, SYSTEM_POWER_AUTHORITY,
};
use crate::view::{Section, SwitchboardAction, TaskControl};
use crate::wait::required_members;

/// This service's own scheduler task id in these tests.
const OWN_PID: u64 = 4242;

/// No optional scope granted — the ordinary unprivileged ceiling.
const NO_SCOPES: ScopeVerdicts = ScopeVerdicts {
    global_process_scope: false,
    memory_pressure: false,
    hardware_scope: false,
};

/// The global process scope granted, so [`ProcessListTransport`]'s records
/// are read exactly like the real gate would serve them.
const GRANTED_SCOPES: ScopeVerdicts = ScopeVerdicts {
    global_process_scope: true,
    memory_pressure: false,
    hardware_scope: false,
};

/// The service with the sampler its worker keeps, each errand carried out as
/// it is handed off.
struct Monitor {
    service: Service,
    sampler: Sampler,
}

impl core::ops::Deref for Monitor {
    type Target = Service;

    fn deref(&self) -> &Service {
        &self.service
    }
}

impl core::ops::DerefMut for Monitor {
    fn deref_mut(&mut self) -> &mut Service {
        &mut self.service
    }
}

impl Monitor {
    fn new(scopes: ScopeVerdicts) -> Self {
        Self {
            service: Service::new(OWN_PID, (None, None), &NO_AUTHORITY),
            sampler: Sampler::new(scopes),
        }
    }

    /// Take the reading wanted at `now_ns`, if one is, adopt it, and give the
    /// session's answers to what that published.
    fn cycle(
        &mut self,
        host: &mut RecordingHost,
        transport: &dyn Transport,
        now_ns: u64,
        authority: &dyn CapabilityQuery,
    ) -> CycleOutcome {
        let Some(ask) = self.service.wanted(now_ns) else {
            return CycleOutcome::Continue;
        };
        self.service.asked(ask);
        let reading = self.sampler.read(transport, ask);
        self.service.read(host, reading, now_ns, authority);
        self.answered(host)
    }

    /// Take the reading due at `now_ns` and adopt it, what it published still
    /// unanswered.
    fn sample(&mut self, host: &mut RecordingHost, now_ns: u64) {
        let ask = self.service.wanted(now_ns).expect("a sample is due");
        self.service.asked(ask);
        let reading = self.sampler.read(&DeadTransport, ask);
        self.service.read(host, reading, now_ns, &NO_AUTHORITY);
    }

    /// Give the service every answer the session has made.
    fn answered(&mut self, host: &mut RecordingHost) -> CycleOutcome {
        while let Some((told, answer)) = host.answers.pop_front() {
            let outcome = self.service.told(host, told, answer);
            if outcome != CycleOutcome::Continue {
                return outcome;
            }
        }
        CycleOutcome::Continue
    }

    fn network_moved(
        &mut self,
        host: &mut RecordingHost,
        transport: &dyn Transport,
        authority: &dyn CapabilityQuery,
    ) {
        self.service.network_moved();
        self.cycle(host, transport, 0, authority);
    }

    fn command(
        &mut self,
        host: &mut RecordingHost,
        command: SwitchboardCommand,
        authority: &dyn CapabilityQuery,
    ) {
        self.service.command(host, command, authority);
        self.answered(host);
    }
}

fn service() -> Monitor {
    Monitor::new(NO_SCOPES)
}

fn test_proc_id(pid: u64) -> ProcId {
    let mut raw = [0u8; 16];
    raw[0..8].copy_from_slice(&pid.to_le_bytes());
    ProcId::from_raw(raw)
}

fn cycle(service: &mut Monitor, host: &mut RecordingHost, now_ns: u64) -> CycleOutcome {
    let outcome = service.cycle(host, &DeadTransport, now_ns, &NO_AUTHORITY);
    service.panel_mut().flush(host);
    outcome
}

#[test]
fn the_first_cycle_publishes_and_notes_each_degraded_measurement_once() {
    let mut host = RecordingHost::new();
    let mut service = service();

    assert_eq!(cycle(&mut service, &mut host, 0), CycleOutcome::Continue);

    assert_eq!(host.published.len(), 1);
    // Every reading this unprivileged ceiling permits was attempted against
    // a dead transport, so each states its own degradation once, in the
    // order the sampler reads them. The capability-gated readings are
    // absent rather than degraded: they were never issued.
    assert_eq!(
        host.degradations,
        alloc::vec![
            DegradedField::ProcessList,
            DegradedField::CpuTime,
            DegradedField::Uptime,
            DegradedField::LoadAverage,
            DegradedField::CpuInfo,
            DegradedField::MemoryPressureBand,
            DegradedField::AudioDevices,
            DegradedField::AudioStreams,
            DegradedField::Identity,
            DegradedField::MemoryTotal,
            DegradedField::ResourceLimits,
            DegradedField::Mounts,
            DegradedField::VolumeIoStats,
            DegradedField::NetResolverServers,
            DegradedField::NetTimeServers,
        ]
    );
    let announced = host.degradations.len();

    // The same failures on the next cycle are not re-announced.
    cycle(&mut service, &mut host, KEEPALIVE_NS);
    assert_eq!(host.degradations.len(), announced);
}

#[test]
fn an_unchanged_summary_is_only_re_published_on_the_keepalive() {
    let mut host = RecordingHost::new();
    let mut service = service();

    cycle(&mut service, &mut host, 0);
    cycle(&mut service, &mut host, KEEPALIVE_NS / 2);
    assert_eq!(host.published.len(), 1);

    cycle(&mut service, &mut host, KEEPALIVE_NS);
    assert_eq!(host.published.len(), 2);
}

/// A reading is asked for once however long it takes: nothing more is asked
/// while it is out, whatever falls due, and what did is asked for as it lands.
#[test]
fn a_reading_still_out_is_not_asked_for_again() {
    let mut host = RecordingHost::new();
    let mut monitor = service();
    let ask = monitor.wanted(0).expect("the first sample");
    assert_eq!((ask.sample, ask.network_moved), (true, false));
    monitor.asked(ask);
    monitor.service.network_moved();
    assert_eq!(monitor.wanted(period(3)), None, "one is out");

    let reading = monitor.sampler.read(&DeadTransport, ask);
    monitor.read(&mut host, reading, period(3), &NO_AUTHORITY);
    let next = monitor.wanted(period(3)).expect("the next, at once");
    assert_eq!((next.sample, next.network_moved), (true, true));
    monitor.asked(next);
    let reading = monitor.sampler.read(&DeadTransport, next);
    monitor.read(&mut host, reading, period(3), &NO_AUTHORITY);
    assert_eq!(monitor.wanted(period(3)), None, "nothing more is due");
}

/// An interface that moves is read alone, before the next sample is due, and
/// leaves that sample where it was.
#[test]
fn a_network_edge_is_read_before_the_next_sample_and_leaves_it_due() {
    let mut host = RecordingHost::new();
    let mut monitor = service();
    cycle(&mut monitor, &mut host, 0);
    assert_eq!(monitor.wanted(1), None);
    monitor.service.network_moved();
    let ask = monitor.wanted(1).expect("the interfaces");
    assert_eq!((ask.sample, ask.network_moved), (false, true));
    monitor.asked(ask);
    let reading = monitor.sampler.read(&DeadTransport, ask);
    monitor.read(&mut host, reading, 1, &NO_AUTHORITY);
    assert_eq!(monitor.wanted(period(1) - 1), None);
    assert!(monitor.wanted(period(1)).is_some_and(|ask| ask.sample));
}

/// A report the session has not answered is not sent it twice; the next
/// sample after its answer offers what still differs.
#[test]
fn a_report_not_yet_answered_is_not_sent_again() {
    let mut host = RecordingHost::new();
    let mut monitor = service();
    watch(&mut monitor, &mut host, true);
    monitor.sample(&mut host, 0);
    monitor.sample(&mut host, KEEPALIVE_NS);
    assert_eq!(
        (
            host.published.len(),
            host.reports.len(),
            host.networks.len()
        ),
        (1, 1, 1),
        "the first of each is unanswered"
    );
    assert_eq!(monitor.answered(&mut host), CycleOutcome::Continue);
    monitor.sample(&mut host, 2 * KEEPALIVE_NS);
    assert_eq!(
        (
            host.published.len(),
            host.reports.len(),
            host.networks.len()
        ),
        (2, 2, 1),
        "the network report the session took is still the one to give"
    );
}

/// The session sends a command as soon as it has answered a summary, so one
/// may be waiting before that answer is read. Taken then, it could be told from
/// no one else's and would be dropped: the click that opens the window lost.
#[test]
fn the_session_s_commands_are_waited_on_once_it_has_answered_and_not_before() {
    let mut host = RecordingHost::new();
    let mut monitor = service();
    monitor.sample(&mut host, 0);
    assert_eq!(host.armed(), required_members(false, false), "unanswered");
    assert_eq!(monitor.answered(&mut host), CycleOutcome::Continue);
    assert_eq!(host.armed(), required_members(true, false));
    cycle(&mut monitor, &mut host, KEEPALIVE_NS);
    assert_eq!(host.published.len(), 2);
    assert_eq!(
        host.armed(),
        required_members(true, false),
        "waited on once"
    );

    let mut host = RecordingHost::new();
    host.publish_refusal = Some(Errno::WouldBlock);
    let mut monitor = service();
    cycle(&mut monitor, &mut host, 0);
    assert_eq!(host.armed(), required_members(false, false), "not taken");

    let mut host = RecordingHost::new();
    host.hear_refusal = Some(Errno::OutOfMemory);
    assert_eq!(cycle(&mut service(), &mut host, 0), CycleOutcome::Deaf);
}

/// What the user asks of a task's window is the session's to do, and its
/// refusal is stated as it lands, with the window as it was.
#[test]
fn a_refused_request_is_stated_once_the_session_answers() {
    let transport = ProcessListTransport::new(two_row_records(OWN_PID, 50));
    let mut host = RecordingHost::new();
    let mut monitor = Monitor::new(GRANTED_SCOPES);
    open(&mut monitor, &mut host, CommandSection::Tasks);
    monitor.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    host.request_refusal = Some(Errno::NotFound);
    let action = SwitchboardAction::Task {
        // The target row's own identity, as the fixture mints it.
        proc_id: ProcId::from_raw([2; 16]),
        control: TaskControl::Switch,
    };
    monitor.panel_mut().act(&mut host, action, &NO_AUTHORITY);
    assert_eq!(
        host.requests,
        [SwitchboardRequest::ActivateOwner { owner: 50 }]
    );
    assert!(host.refusals.is_empty(), "not answered yet");
    assert_eq!(monitor.answered(&mut host), CycleOutcome::Continue);
    assert_eq!(host.refused_actions(), ["switch to that task's window"]);
    assert!(monitor.panel().is_open());
}

/// The network report goes to the session once and again only when it
/// changes: not on every sample, and not for an edge that reads the same.
#[test]
fn the_network_report_is_published_once_until_it_changes() {
    let mut host = RecordingHost::new();
    let mut service = service();
    cycle(&mut service, &mut host, 0);
    assert_eq!(
        host.networks,
        [NetworkReport::UNMEASURED],
        "an instance that may not read the interfaces says so once"
    );
    cycle(&mut service, &mut host, KEEPALIVE_NS);
    service.network_moved(&mut host, &DeadTransport, &NO_AUTHORITY);
    assert_eq!(host.networks.len(), 1);
}

#[test]
fn a_network_report_held_back_by_back_pressure_is_offered_again_next_sample() {
    let mut host = RecordingHost::new();
    host.network_refusal = Some(Errno::WouldBlock);
    let mut service = service();
    cycle(&mut service, &mut host, 0);
    assert_eq!(
        host.networks.len(),
        1,
        "offered, and the session could not take it"
    );
    host.network_refusal = None;
    cycle(&mut service, &mut host, KEEPALIVE_NS);
    assert_eq!(host.networks, [NetworkReport::UNMEASURED; 2]);
    cycle(&mut service, &mut host, 2 * KEEPALIVE_NS);
    assert_eq!(host.networks.len(), 2, "and never again once it is taken");
}

/// A report the session refused is not one it holds: it is stated once and
/// offered again at every sample until the session takes it.
#[test]
fn a_refused_network_report_is_stated_once_and_offered_until_taken() {
    let mut host = RecordingHost::new();
    host.network_refusal = Some(Errno::TimedOut);
    let mut service = service();
    cycle(&mut service, &mut host, 0);
    cycle(&mut service, &mut host, KEEPALIVE_NS);
    assert_eq!(host.networks.len(), 2, "still pending after the refusal");
    let stated = |host: &RecordingHost| {
        host.refusals
            .iter()
            .filter(|(action, _)| action == "publish the network report")
            .count()
    };
    assert_eq!(stated(&host), 1, "a refusal is stated once");

    host.network_refusal = None;
    cycle(&mut service, &mut host, 2 * KEEPALIVE_NS);
    assert_eq!(host.networks.len(), 3);
    cycle(&mut service, &mut host, 3 * KEEPALIVE_NS);
    assert_eq!(host.networks.len(), 3, "taken, so never again");
    assert_eq!(stated(&host), 1);
}

/// A notice whose interfaces read differently is a new report for the
/// session.
#[test]
fn a_changed_network_report_is_published_again() {
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    cycle(&mut service, &mut host, 0);
    assert_eq!(host.networks, [NetworkReport::UNMEASURED]);
    let one = NetStateTransport(alloc::vec![NetInterfaceStateRecord {
        name: if_name(b"eth0"),
        kind: tairix_abi::net_ipc::NetIfKind::Ethernet,
        link_up: true,
        addr_count: 0,
        addrs: [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS],
        discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
    }]);
    service.network_moved(&mut host, &one, &NO_AUTHORITY);
    assert_eq!(host.networks.len(), 2);
    assert!(host.networks[1].is_measured());
    assert_eq!(host.networks[1].interfaces().count(), 1);
    service.network_moved(&mut host, &one, &NO_AUTHORITY);
    assert_eq!(host.networks.len(), 2, "the same interfaces again");
}

#[test]
fn publishing_continues_while_a_window_is_open_and_after_it_closes() {
    let mut host = RecordingHost::new();
    let mut service = service();

    cycle(&mut service, &mut host, 0);
    assert_eq!(host.published.len(), 1);

    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        &NO_AUTHORITY,
    );
    assert!(service.panel().is_open());
    assert_eq!(host.armed(), required_members(true, true));

    cycle(&mut service, &mut host, KEEPALIVE_NS);
    assert_eq!(host.published.len(), 2);

    service.panel_mut().close(&mut host);
    assert!(!service.panel().is_open());
    assert_eq!(host.armed(), required_members(true, false));

    cycle(&mut service, &mut host, KEEPALIVE_NS * 2);
    assert_eq!(host.published.len(), 3);
}

#[test]
fn an_unbound_endpoint_stops_the_service_cleanly() {
    let mut host = RecordingHost::new();
    host.publish_refusal = Some(Errno::NotFound);
    let mut service = service();

    assert_eq!(
        cycle(&mut service, &mut host, 0),
        CycleOutcome::SessionUnbound
    );
}

#[test]
fn a_session_that_refuses_this_instance_stops_the_service_abnormally() {
    let mut host = RecordingHost::new();
    host.publish_refusal = Some(Errno::PermissionDenied);
    let mut service = service();

    assert_eq!(
        cycle(&mut service, &mut host, 0),
        CycleOutcome::SessionRefused
    );
}

#[test]
fn repeated_publish_failures_eventually_stop_the_service() {
    let mut host = RecordingHost::new();
    host.publish_refusal = Some(Errno::DeviceFault);
    let mut service = service();

    for attempt in 1..MAX_CONSECUTIVE_PUBLISH_FAILURES {
        assert_eq!(
            cycle(
                &mut service,
                &mut host,
                u64::from(attempt).saturating_mul(crate::SAMPLE_PERIOD_NS)
            ),
            CycleOutcome::Continue
        );
    }
    assert_eq!(
        cycle(
            &mut service,
            &mut host,
            u64::from(MAX_CONSECUTIVE_PUBLISH_FAILURES).saturating_mul(crate::SAMPLE_PERIOD_NS)
        ),
        CycleOutcome::PublishFailed
    );
    assert_eq!(
        host.published.len(),
        MAX_CONSECUTIVE_PUBLISH_FAILURES as usize
    );
}

#[test]
fn a_session_that_has_not_drained_its_queue_never_stops_the_service() {
    let mut host = RecordingHost::new();
    host.publish_refusal = Some(Errno::WouldBlock);
    let mut service = service();

    let periods = MAX_CONSECUTIVE_PUBLISH_FAILURES * 4;
    for period in 1..=periods {
        assert_eq!(
            cycle(
                &mut service,
                &mut host,
                u64::from(period).saturating_mul(crate::SAMPLE_PERIOD_NS)
            ),
            CycleOutcome::Continue
        );
    }

    // Every period tried, so the summary is offered the moment the session
    // drains rather than waiting on a keepalive.
    assert_eq!(host.published.len(), periods as usize);
    host.publish_refusal = None;
    assert_eq!(
        cycle(
            &mut service,
            &mut host,
            u64::from(periods + 1).saturating_mul(crate::SAMPLE_PERIOD_NS)
        ),
        CycleOutcome::Continue
    );
    assert_eq!(host.published.len(), periods as usize + 1);
}

#[test]
fn back_pressure_does_not_clear_the_give_up_budget() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let mut period = 0;
    let mut next = |host: &mut RecordingHost, service: &mut Monitor, refusal| {
        host.publish_refusal = refusal;
        period += 1;
        cycle(service, host, period * crate::SAMPLE_PERIOD_NS)
    };

    for _ in 1..MAX_CONSECUTIVE_PUBLISH_FAILURES {
        assert_eq!(
            next(&mut host, &mut service, Some(Errno::DeviceFault)),
            CycleOutcome::Continue
        );
    }
    assert_eq!(
        next(&mut host, &mut service, Some(Errno::WouldBlock)),
        CycleOutcome::Continue
    );
    assert_eq!(
        next(&mut host, &mut service, Some(Errno::DeviceFault)),
        CycleOutcome::PublishFailed
    );
}

/// Watch (or stop watching) as the session's command would.
fn watch(service: &mut Monitor, host: &mut RecordingHost, watch: bool) {
    service.command(
        host,
        SwitchboardCommand::WatchMachine { watch },
        &NO_AUTHORITY,
    );
}

/// The `n`th sample period's instant.
fn period(n: u64) -> u64 {
    n.saturating_mul(crate::SAMPLE_PERIOD_NS)
}

#[test]
fn a_watch_publishes_from_the_sample_in_hand_at_once() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    assert!(host.reports.is_empty(), "nothing watches yet");

    watch(&mut service, &mut host, true);
    assert_eq!(
        host.reports.len(),
        1,
        "the screensaver is not left blank a period"
    );
    assert!(service.is_watched());
}

#[test]
fn a_watch_before_any_sample_waits_for_one_rather_than_report_an_empty_machine() {
    let mut host = RecordingHost::new();
    let mut service = service();
    watch(&mut service, &mut host, true);
    assert!(host.reports.is_empty());

    let _ = cycle(&mut service, &mut host, 0);
    assert_eq!(host.reports.len(), 1);
}

#[test]
fn a_watched_service_publishes_a_report_each_sample_and_an_unwatched_one_none() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    watch(&mut service, &mut host, true);
    for n in 1..=3 {
        let _ = cycle(&mut service, &mut host, period(n));
    }
    assert_eq!(host.reports.len(), 4, "one at the watch, then one a sample");
    // Back off within a period: no sample is due, so no report is either.
    let _ = cycle(&mut service, &mut host, period(3) + 1);
    assert_eq!(host.reports.len(), 4);

    watch(&mut service, &mut host, false);
    for n in 4..=6 {
        let _ = cycle(&mut service, &mut host, period(n));
    }
    assert_eq!(host.reports.len(), 4);
    assert!(!service.is_watched());
}

#[test]
fn a_report_goes_out_even_when_the_tray_summary_has_not_changed() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    watch(&mut service, &mut host, true);
    let _ = cycle(&mut service, &mut host, period(1));
    assert_eq!(
        host.published.len(),
        1,
        "the unchanged summary waits its keepalive"
    );
    assert_eq!(host.reports.len(), 2);
}

#[test]
fn the_session_answering_that_nobody_watches_stops_the_reports_quietly() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    host.report_refusal = Some(Errno::BrokenPipe);
    watch(&mut service, &mut host, true);
    assert!(!service.is_watched());

    host.report_refusal = None;
    let _ = cycle(&mut service, &mut host, period(1));
    assert_eq!(host.reports.len(), 1, "the refused one alone");
    assert!(
        host.refused_actions().is_empty(),
        "an ended watch is not a fault"
    );
}

/// One screensaver gives way to another while a report is out: the session's
/// answer that nobody watched is to the first, and does not end the second,
/// which has a report of its own at once.
#[test]
fn an_answer_to_an_earlier_watch_does_not_end_the_one_after_it() {
    let mut host = RecordingHost::new();
    let mut monitor = service();
    let _ = cycle(&mut monitor, &mut host, 0);
    let command = |monitor: &mut Monitor, host: &mut RecordingHost, watch| {
        let command = SwitchboardCommand::WatchMachine { watch };
        monitor.service.command(host, command, &NO_AUTHORITY);
    };
    host.report_refusal = Some(Errno::BrokenPipe);
    command(&mut monitor, &mut host, true);
    command(&mut monitor, &mut host, false);
    command(&mut monitor, &mut host, true);
    assert_eq!(host.reports.len(), 1, "one is out");

    host.report_refusal = None;
    monitor.answered(&mut host);
    assert!(monitor.is_watched());
    assert_eq!(host.reports.len(), 2);

    command(&mut monitor, &mut host, true);
    command(&mut monitor, &mut host, false);
    assert_eq!(host.reports.len(), 3);
    monitor.answered(&mut host);
    assert!(!monitor.is_watched());
    assert_eq!(host.reports.len(), 3, "nobody watches");
}

#[test]
fn an_unexpected_refusal_stops_the_reports_states_why_and_spares_the_tray() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    host.report_refusal = Some(Errno::OutOfRange);
    watch(&mut service, &mut host, true);
    assert!(!service.is_watched());
    assert_eq!(host.refused_actions(), ["publish the machine report"]);

    for n in 1..=MAX_CONSECUTIVE_PUBLISH_FAILURES {
        assert_eq!(
            cycle(&mut service, &mut host, period(u64::from(n))),
            CycleOutcome::Continue,
            "the report's refusal never spends the tray's budget"
        );
    }
    assert_eq!(host.reports.len(), 1);
}

#[test]
fn back_pressure_on_a_report_keeps_the_watch() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    host.report_refusal = Some(Errno::WouldBlock);
    watch(&mut service, &mut host, true);
    assert!(service.is_watched());

    host.report_refusal = None;
    let _ = cycle(&mut service, &mut host, period(1));
    assert_eq!(host.reports.len(), 2);
}

#[test]
fn a_session_gone_mid_watch_stops_the_service_as_a_summary_would() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let _ = cycle(&mut service, &mut host, 0);
    watch(&mut service, &mut host, true);
    host.publish_refusal = Some(Errno::NotFound);
    host.report_refusal = Some(Errno::NotFound);
    // A keepalive is what reaches the endpoint on an unchanged summary.
    assert_eq!(
        cycle(&mut service, &mut host, KEEPALIVE_NS),
        CycleOutcome::SessionUnbound
    );
    assert!(
        host.refusals.is_empty(),
        "the summary's answer ends it, with nothing to say of the report: {:?}",
        host.refusals
    );
}

#[test]
fn an_open_command_shows_the_panel_without_waiting_for_a_cycle() {
    let mut host = RecordingHost::new();
    let mut service = service();

    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Recovery,
        },
        &NO_AUTHORITY,
    );

    assert_eq!(service.panel().section(), Some(Section::Recovery));
    assert_eq!(host.opened, 1);
    assert!(host.published.is_empty());
}

#[test]
fn a_seat_report_is_folded_into_the_panel_at_once() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let report = SeatReport::new(2, &[11]).expect("valid report");

    service.command(
        &mut host,
        SwitchboardCommand::SeatReport { report },
        &NO_AUTHORITY,
    );

    assert_eq!(service.panel().session_report().seat.owners(), &[11]);
}

#[test]
fn an_owner_bundle_report_reaches_the_task_rows_it_names() {
    let target_pid = 50;
    let transport = ProcessListTransport::new(two_row_records(OWN_PID, target_pid));
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    // A cycle first, so the service holds a real process list to key against.
    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    // The target row's own attested identity, as the fixture mints it.
    let owner = ProcId::from_raw([2; 16]);

    service.command(
        &mut host,
        SwitchboardCommand::OwnerBundle {
            owner,
            bundle: OwnerBundleDir::new("/System/Applications/terminal.app").expect("in bounds"),
        },
        &NO_AUTHORITY,
    );
    // Applied on the next rebuild, which opening the panel takes.
    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        &NO_AUTHORITY,
    );
    let row = service
        .panel()
        .model()
        .model
        .tasks
        .iter()
        .find(|task| task.proc_id == owner)
        .expect("the owner is still sampled");
    assert_eq!(
        row.bundle.as_deref(),
        Some("/System/Applications/terminal.app"),
        "the reported bundle must reach the row it names"
    );
    // And only that row: a process nothing was reported for keeps no bundle.
    assert!(
        service
            .panel()
            .model()
            .model
            .tasks
            .iter()
            .any(|task| task.proc_id != owner && task.bundle.is_none()),
        "an unreported process must stay on its class icon"
    );
}

#[test]
fn an_owner_bundle_for_a_process_that_is_not_running_names_no_row() {
    let transport = ProcessListTransport::new(two_row_records(OWN_PID, 50));
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);

    // A stranger's identity: reported, then pruned against the live process
    // list, so it can never lend its picture to a row it does not name.
    service.command(
        &mut host,
        SwitchboardCommand::OwnerBundle {
            owner: ProcId::from_raw([0xAB; 16]),
            bundle: OwnerBundleDir::new("/System/Applications/Stranger.app").expect("in bounds"),
        },
        &NO_AUTHORITY,
    );
    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        &NO_AUTHORITY,
    );
    assert!(
        service
            .panel()
            .model()
            .model
            .tasks
            .iter()
            .all(|task| task.bundle.is_none()),
        "no row may wear a bundle reported for a process that is not there"
    );
}

/// A frame report the tests below feed the service.
fn frame_report() -> FrameReport {
    FrameReport {
        screen_px: 1920 * 1080,
        damaged_px: 3_200,
        blended_px: 42_000,
        opaque_px: 1_100,
        dirty_rects: 3,
        present_calls: 1,
        chrome_hits: 12,
        chrome_misses: 1,
        layers: 0,
    }
}

/// Open the panel on a named section, as the session's own `OpenPanel`
/// command does.
fn open(service: &mut Monitor, host: &mut RecordingHost, section: CommandSection) {
    service.command(
        host,
        SwitchboardCommand::OpenPanel { section },
        &NO_AUTHORITY,
    );
}

#[test]
fn a_frame_report_does_not_rebuild_the_model_while_the_panel_is_closed() {
    let mut host = RecordingHost::new();
    let mut service = service();
    let before = service.panel().model().clone();

    service.command(
        &mut host,
        SwitchboardCommand::FrameReport {
            report: frame_report(),
        },
        &NO_AUTHORITY,
    );

    assert_eq!(
        service.panel().session_report().frame,
        Some(frame_report()),
        "the report itself is still adopted: that is a field write, not a rebuild"
    );
    assert_eq!(
        *service.panel().model(),
        before,
        "with no window open, nothing may be rebuilt for a report nothing can show"
    );
    assert_eq!(host.presents, 0, "and nothing may be presented");
}

#[test]
fn a_seat_report_does_not_rebuild_the_model_while_the_panel_is_closed() {
    let target_pid = 50;
    let transport = ProcessListTransport::new(two_row_records(OWN_PID, target_pid));
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    let report = SeatReport::new(1, &[target_pid]).expect("valid report");
    let before = service.panel().model().clone();

    service.command(
        &mut host,
        SwitchboardCommand::SeatReport { report },
        &NO_AUTHORITY,
    );

    assert_eq!(
        service.panel().session_report().seat.owners(),
        &[target_pid]
    );
    assert_eq!(
        *service.panel().model(),
        before,
        "with no window open, nothing may be rebuilt for a report nothing can show"
    );

    // The premise, and the freshness guarantee: opening the panel is what
    // folds it in, and it really does change what the page shows.
    open(&mut service, &mut host, CommandSection::Recovery);
    assert_ne!(
        *service.panel().model(),
        before,
        "the report this test withholds must be one that changes the page"
    );
}

/// Two sampled rows: the service's own, and a target task grouped into an
/// activity by the tests below.
fn two_row_records(self_pid: u64, target_pid: u64) -> Vec<ProcessRecord> {
    alloc::vec![
        process_record(
            self_pid,
            ProcId::from_raw([1; 16]),
            DEFAULT_UID,
            ProcessState::Running,
            b"switchboard"
        ),
        process_record(
            target_pid,
            ProcId::from_raw([2; 16]),
            DEFAULT_UID,
            ProcessState::Running,
            b"task"
        ),
    ]
}

#[test]
fn a_cycle_before_the_deadline_is_a_no_op() {
    let transport = ProcessListTransport::new(alloc::vec![process_record(
        10,
        test_proc_id(10),
        DEFAULT_UID,
        ProcessState::Running,
        b"alpha"
    )]);
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);

    // First cycle samples immediately (deadline is 0).
    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    assert_eq!(host.published.len(), 1);
    let requests = transport.request_count();

    // A second cycle before the deadline does nothing.
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS / 2,
        &NO_AUTHORITY,
    );
    assert_eq!(host.published.len(), 1);
    assert_eq!(transport.request_count(), requests);
}

#[test]
fn a_cycle_at_the_deadline_samples_exactly_once_and_advances_the_deadline() {
    let transport = ProcessListTransport::new(alloc::vec![process_record(
        10,
        test_proc_id(10),
        DEFAULT_UID,
        ProcessState::Running,
        b"alpha"
    )]);
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);

    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    let requests_after_one = transport.request_count();
    assert!(requests_after_one > 0);

    // At the deadline it samples again. A later sample costs fewer queries
    // than the first, because the static and slow-moving readings are not
    // due, so the evidence that a sample happened is that *some* queries
    // were issued.
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS,
        &NO_AUTHORITY,
    );
    let requests_after_two = transport.request_count();
    assert!(requests_after_two > requests_after_one);

    // And the deadline has moved: another cycle immediately is a no-op.
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS,
        &NO_AUTHORITY,
    );
    assert_eq!(transport.request_count(), requests_after_two);
}

#[test]
fn many_sub_deadline_cycles_produce_exactly_one_sample_once_the_deadline_passes() {
    let transport = ProcessListTransport::new(alloc::vec![process_record(
        10,
        test_proc_id(10),
        DEFAULT_UID,
        ProcessState::Running,
        b"alpha"
    )]);
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);

    service.cycle(&mut host, &transport, 0, &NO_AUTHORITY);
    let requests_after_one = transport.request_count();

    // Many cycles before the deadline.
    for i in 1..100 {
        service.cycle(
            &mut host,
            &transport,
            (crate::SAMPLE_PERIOD_NS / 100) * i,
            &NO_AUTHORITY,
        );
    }
    assert_eq!(transport.request_count(), requests_after_one);

    // Once it passes, one sample happens: further queries are issued, and
    // the cycle straight after it issues none.
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS + 1,
        &NO_AUTHORITY,
    );
    let requests_after_two = transport.request_count();
    assert!(requests_after_two > requests_after_one);
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS + 1,
        &NO_AUTHORITY,
    );
    assert_eq!(transport.request_count(), requests_after_two);
}

#[test]
fn an_unchanged_sample_one_period_later_presents_nothing_new() {
    let transport = ProcessListTransport::new(alloc::vec![process_record(
        10,
        test_proc_id(10),
        DEFAULT_UID,
        ProcessState::Running,
        b"alpha"
    )]);
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        &NO_AUTHORITY,
    );
    // The first sample has no prior reading to diff a per-process CPU share
    // against, so it measures as unmeasured; the second sample is the first
    // one that can measure a share at all (0%, the fixture's rows never
    // advance their recorded CPU time) and so still differs from the first.
    // From the third sample on the reading itself is steady, but the row's
    // plotted CPU history is still one reading longer each time, so the
    // sparkline genuinely differs until that ring is full: settle it first,
    // then measure, so "unchanged" is asked of a composition that has
    // actually stopped changing.
    let settle = TASK_HISTORY_LEN + 2;
    for step in 0..settle {
        let now = crate::SAMPLE_PERIOD_NS.saturating_mul(step as u64);
        service.cycle(&mut host, &transport, now, &NO_AUTHORITY);
        service.panel_mut().flush(&mut host);
    }
    let presents = host.presents;

    // One full sample period later still, the transport reports the exact
    // same process list and the measured share is the same steady 0%.
    // Nothing the composition draws differs, so this must not present
    // again.
    service.cycle(
        &mut host,
        &transport,
        crate::SAMPLE_PERIOD_NS.saturating_mul(settle as u64),
        &NO_AUTHORITY,
    );
    service.panel_mut().flush(&mut host);

    assert_eq!(host.presents, presents);
}

// ---- power transitions -------------------------------------------------

#[test]
fn a_power_command_plays_the_end_sound_out_before_acting() {
    for action in [PowerAction::PowerOff, PowerAction::Restart] {
        let mut host = RecordingHost::new();
        let mut service = service();

        service.command(
            &mut host,
            SwitchboardCommand::Power { action },
            &SYSTEM_POWER_AUTHORITY,
        );
        assert_eq!(host.end_cues, 1);
        assert!(host.powered.is_empty(), "the power waits on the sound");

        // An answer that is not the end sound's moves nothing.
        service.end_sound_answered(&mut host);
        assert!(host.powered.is_empty());

        host.end_over = true;
        service.end_sound_answered(&mut host);
        assert_eq!(host.powered, alloc::vec![action]);
        assert!(
            host.refusals.is_empty(),
            "a granted transition states no refusal"
        );
        // Answered once: a stray later answer acts on nothing.
        service.end_sound_answered(&mut host);
        assert_eq!(host.powered, alloc::vec![action]);
    }
}

#[test]
fn a_machine_that_cannot_ask_for_its_end_sound_powers_off_at_once() {
    let mut host = RecordingHost::new();
    host.cue_refusal = Some(Errno::NotFound);
    let mut service = service();
    service.command(
        &mut host,
        SwitchboardCommand::Power {
            action: PowerAction::PowerOff,
        },
        &SYSTEM_POWER_AUTHORITY,
    );
    assert_eq!(host.powered, alloc::vec![PowerAction::PowerOff]);
}

#[test]
fn a_change_of_mind_while_the_end_sound_plays_is_the_one_acted_on() {
    let mut host = RecordingHost::new();
    let mut service = service();
    for action in [PowerAction::PowerOff, PowerAction::Restart] {
        service.command(
            &mut host,
            SwitchboardCommand::Power { action },
            &SYSTEM_POWER_AUTHORITY,
        );
    }
    assert_eq!(host.end_cues, 1, "the sound is asked for once");
    host.end_over = true;
    service.end_sound_answered(&mut host);
    assert_eq!(host.powered, alloc::vec![PowerAction::Restart]);
}

#[test]
fn a_power_command_without_the_capability_is_refused_and_never_attempted() {
    let mut host = RecordingHost::new();
    let mut service = service();

    service.command(
        &mut host,
        SwitchboardCommand::Power {
            action: PowerAction::PowerOff,
        },
        &NO_AUTHORITY,
    );

    assert!(
        host.powered.is_empty(),
        "the machine is never asked to stop without the authority to stop it"
    );
    assert_eq!(host.end_cues, 0, "nor does it sound an end it may not make");
    assert_eq!(
        host.refusals,
        alloc::vec![(
            String::from("power the machine off"),
            Errno::PermissionDenied
        )]
    );
}

#[test]
fn a_capability_that_is_not_the_power_one_still_refuses() {
    // Holding some other authority is not holding this one: the check names
    // the capability it needs rather than settling for "privileged enough".
    let mut host = RecordingHost::new();
    let mut service = service();

    service.command(
        &mut host,
        SwitchboardCommand::Power {
            action: PowerAction::Restart,
        },
        &PROC_CONTROL_AUTHORITY,
    );

    assert!(host.powered.is_empty());
    assert_eq!(
        host.refused_actions(),
        alloc::vec!["restart the machine"],
        "the refusal names the transition that did not happen"
    );
}

#[test]
fn a_kernel_refusal_of_a_permitted_transition_is_stated_and_the_service_lives_on() {
    // The capability is held, so the call is made — and comes back, which
    // only happens when the kernel refused (a platform with no reset
    // primitive, say). The user is told and the service keeps monitoring.
    let mut host = RecordingHost::new();
    host.power_refusal = Some(Errno::NotSupported);
    host.end_over = true;
    let mut service = service();

    service.command(
        &mut host,
        SwitchboardCommand::Power {
            action: PowerAction::Restart,
        },
        &SYSTEM_POWER_AUTHORITY,
    );
    service.end_sound_answered(&mut host);

    assert_eq!(host.powered, alloc::vec![PowerAction::Restart]);
    assert_eq!(
        host.refusals,
        alloc::vec![(String::from("restart the machine"), Errno::NotSupported)]
    );

    // Still a live monitor: the next cycle still publishes.
    assert_eq!(cycle(&mut service, &mut host, 0), CycleOutcome::Continue);
    assert_eq!(host.published.len(), 1);
}

#[test]
fn the_published_power_flag_tracks_the_live_capability() {
    // Unheld: the summary says so, so the desktop's Restart and Shut Down
    // rows render refused rather than offering an action nothing can carry
    // out.
    let mut host = RecordingHost::new();
    let mut service = service();
    service.cycle(&mut host, &DeadTransport, 0, &NO_AUTHORITY);
    assert_eq!(host.published.len(), 1);
    assert!(!host.published[0].power_capable);

    // Held: the very next publish attests it, without waiting for a
    // restart — the flag is re-read every cycle rather than cached.
    service.cycle(
        &mut host,
        &DeadTransport,
        KEEPALIVE_NS,
        &SYSTEM_POWER_AUTHORITY,
    );
    assert_eq!(host.published.len(), 2);
    assert!(host.published[1].power_capable);

    // Dropped again: the attestation is withdrawn just as promptly.
    service.cycle(&mut host, &DeadTransport, KEEPALIVE_NS * 2, &NO_AUTHORITY);
    assert_eq!(host.published.len(), 3);
    assert!(!host.published[2].power_capable);
}

#[test]
fn a_derived_summary_never_claims_power_authority_on_its_own() {
    // The derivation reads measurements, which carry no authority, so its
    // own answer is always the denied one; only the service's live check
    // can raise it.
    let summary = crate::derive::derive_summary(
        &crate::sample::Sample::default(),
        &mut crate::derive::Hysteresis::new(),
    );
    assert!(!summary.power_capable);
}

#[test]
fn wait_timeout_ns_shrinks_as_the_deadline_approaches() {
    let mut service = Monitor::new(NO_SCOPES);
    let mut host = RecordingHost::new();

    // Deadline is 0, so it's already overdue.
    service.cycle(&mut host, &DeadTransport, 0, &NO_AUTHORITY);
    // Next deadline is SAMPLE_PERIOD_NS.

    let t1 = service.wait_timeout_ns(0);
    let t2 = service.wait_timeout_ns(crate::SAMPLE_PERIOD_NS / 2);

    assert_eq!(t1, crate::SAMPLE_PERIOD_NS);
    assert_eq!(t2, crate::SAMPLE_PERIOD_NS / 2);
}

#[test]
fn a_cycle_that_costs_a_whole_period_still_parks_for_one() {
    let mut service = Monitor::new(NO_SCOPES);
    let mut host = RecordingHost::new();

    let entered = 0;
    service.cycle(&mut host, &DeadTransport, entered, &NO_AUTHORITY);
    let finished = entered + 3 * crate::SAMPLE_PERIOD_NS;

    let timeout = service.wait_timeout_ns(finished);

    assert_eq!(timeout, crate::SAMPLE_PERIOD_NS);
    // And the adopted deadline is the one the next cycle checks, so the
    // sample after this park is due exactly when the park ends.
    assert_eq!(
        service.cycle(
            &mut host,
            &DeadTransport,
            finished + crate::SAMPLE_PERIOD_NS - 1,
            &NO_AUTHORITY
        ),
        CycleOutcome::Continue
    );
    assert_eq!(
        host.published.len(),
        1,
        "a cycle before the adopted deadline samples nothing"
    );
}

/// No panel model is built for a window closed or not on show, however the
/// machine moves; showing the window builds it from the newest sample.
#[test]
fn a_window_closed_or_not_on_show_costs_no_model_until_it_is_shown() {
    let records = |pid| {
        alloc::vec![process_record(
            pid,
            test_proc_id(pid),
            DEFAULT_UID,
            ProcessState::Running,
            b"task"
        )]
    };
    let first = ProcessListTransport::new(records(10));
    let second = ProcessListTransport::new(records(20));
    let pids = |service: &Service| -> Vec<ProcId> {
        service
            .panel()
            .model()
            .model
            .tasks
            .iter()
            .map(|task| task.proc_id)
            .collect()
    };
    let mut host = RecordingHost::new();
    let mut service = Monitor::new(GRANTED_SCOPES);
    service.cycle(&mut host, &first, 0, &NO_AUTHORITY);
    assert!(pids(&service).is_empty(), "no window, no model");
    assert_eq!(host.published.len(), 1, "the tray is told all the same");

    service.command(
        &mut host,
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        &NO_AUTHORITY,
    );
    assert_eq!(pids(&service), [test_proc_id(10)], "opening builds it");
    service.panel_mut().flush(&mut host);
    let presents = host.presents;

    service.set_shown(&mut host, &NO_AUTHORITY, false);
    service.cycle(&mut host, &second, crate::SAMPLE_PERIOD_NS, &NO_AUTHORITY);
    service.panel_mut().flush(&mut host);
    assert_eq!(
        pids(&service),
        [test_proc_id(10)],
        "not rebuilt while hidden"
    );
    assert_eq!(host.presents, presents, "nor presented");

    service.set_shown(&mut host, &NO_AUTHORITY, true);
    assert_eq!(
        pids(&service),
        [test_proc_id(20)],
        "shown, it reads the newest sample"
    );
    service.panel_mut().flush(&mut host);
    assert_eq!(host.presents, presents + 1);
}
