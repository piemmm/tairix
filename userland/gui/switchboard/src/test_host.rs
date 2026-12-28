//! Test doubles shared by the panel and service unit tests: one recording
//! [`ServiceHost`], one deliberately dead `sysinfo` transport, and one
//! fixed capability set.
//!
//! They live here rather than in either test file so the two suites drive
//! exactly the same stand-ins and cannot drift apart.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::driver::display::{DamageList, DamageRect, DisplayFormat, DisplayMode};
use tairix_abi::driver::filesystem::{MountFlags, VolumeStats};
use tairix_abi::net_ipc::{
    NetIfKind, NetInterfaceFactsRecord, NetInterfaceStateRecord, IF_NAME_LEN,
};
use tairix_abi::switchboard_ipc::{MachineReport, NetworkReport, SwitchboardRequest, TraySummary};
use tairix_abi::sysinfo::{
    MountAvailability, MountRecord, MountVolumeState, PageRequest, ProcessRecord, ProcessState,
    SysinfoQueryId, SysinfoRequestHeader, VOLUME_ID_LEN,
};
use tairix_abi::window_ipc::{AppMenu, WindowRegion};
use tairix_abi::{
    CapabilityId, CapabilityQuery, Errno, PowerAction, ProcId, SchedPriority, Signal,
};
use tairix_font::BitmapFont;
use tairix_geometry::{Rect, Region, Scale};
use tairix_procinfo::Transport;
use tairix_theme::Theme;
use tairix_window::{present_damage_list, Repaint};

use crate::errand::{Report, Told};
use crate::sample::{DegradedField, ProcessSummary, Sample};
use crate::service::{PanelLayout, ServiceHost};
use crate::view::Switchboard;
use crate::wait::{required_members, WaitToken};

/// The uid [`process_summary`] gives a fixture row when the caller does not
/// need to vary it — an ordinary, unprivileged owner distinct from the
/// service's own fixture pid used across the panel/service test suites.
pub(crate) const DEFAULT_UID: u32 = 1000;

/// One sampled process, its never-reused instance identity derived from
/// its task id so two fixtures never collide, with the ordinary
/// [`DEFAULT_UID`] owner, no measured memory footprint, and
/// [`SchedPriority::Normal`] — the shape most tests need.
pub(crate) fn process_summary(
    pid: u64,
    state: ProcessState,
    name: &[u8],
    cpu_permille: Option<u16>,
) -> ProcessSummary {
    process_summary_with(
        pid,
        state,
        name,
        cpu_permille,
        DEFAULT_UID,
        0,
        SchedPriority::Normal,
    )
}

/// The per-process storage I/O figures a fixture row carries when the test
/// is not about them: nothing read, nothing written.
pub(crate) const NO_IO: (u64, u64) = (0, 0);

/// [`process_summary`], with every pressure/activity-relevant field the
/// caller needs to vary spelled out explicitly.
pub(crate) fn process_summary_with(
    pid: u64,
    state: ProcessState,
    name: &[u8],
    cpu_permille: Option<u16>,
    uid: u32,
    mem_bytes: u64,
    priority: SchedPriority,
) -> ProcessSummary {
    let mut raw = [0u8; 16];
    raw[0..8].copy_from_slice(&pid.to_le_bytes());
    ProcessSummary {
        pid,
        proc_id: ProcId::from_raw(raw),
        name: name.to_vec(),
        state,
        uid,
        cpu: 0,
        mem_bytes,
        priority,
        cpu_permille,
        io_bytes_read: NO_IO.0,
        io_bytes_written: NO_IO.1,
    }
}

/// A sample carrying exactly `processes` and no other reading.
pub(crate) fn sample_with(processes: Vec<ProcessSummary>) -> Sample {
    Sample {
        processes,
        ..Sample::default()
    }
}

/// An interface name, NUL-padded as the wire carries it.
pub(crate) fn if_name(name: &[u8]) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name);
    out
}

/// One Ethernet interface the inventory names.
pub(crate) fn iface(name: &str) -> NetInterfaceFactsRecord {
    NetInterfaceFactsRecord {
        name: if_name(name.as_bytes()),
        mac: [0x52, 0x54, 0x00, 0xa3, 0x1f, 0x0b],
        mtu: 1_500,
        kind: NetIfKind::Ethernet,
        offloads: 0,
        rx_queues: 1,
    }
}

/// A mount of `volume` at `target`, projected from `source`, with
/// `total`/`avail` blocks of `block` bytes each.
pub(crate) fn mount_of(
    source: &str,
    target: &str,
    volume: [u8; VOLUME_ID_LEN],
    block: u32,
    total: u64,
    avail: u64,
) -> MountRecord {
    MountRecord::new(
        source.as_bytes(),
        target.as_bytes(),
        b"arxfs",
        MountFlags::default(),
        MountVolumeState {
            usage: VolumeStats {
                block_size: block,
                in_reserve: false,
                total_blocks: total,
                free_blocks: avail,
                avail_blocks: avail,
                files: 0,
                files_free: 0,
            },
            availability: MountAvailability::Available,
            medium: None,
        },
        volume,
    )
    .expect("a valid mount record")
}

/// `record` with the live availability the mount snapshot would overlay.
pub(crate) fn with_availability(
    record: &MountRecord,
    availability: MountAvailability,
) -> MountRecord {
    MountRecord::new(
        record.source_bytes(),
        record.target_bytes(),
        record.fstype_bytes(),
        record.flags(),
        MountVolumeState {
            usage: record.usage(),
            availability,
            medium: record.medium(),
        },
        record.volume_id(),
    )
    .expect("a valid mount record")
}

/// A capability set that holds exactly the listed capabilities.
pub(crate) struct FixedAuthority(pub(crate) &'static [CapabilityId]);

impl CapabilityQuery for FixedAuthority {
    fn holds(&self, cap: CapabilityId) -> bool {
        self.0.contains(&cap)
    }
}

/// Holds nothing at all.
pub(crate) const NO_AUTHORITY: FixedAuthority = FixedAuthority(&[]);

/// Holds only the process-control capability the recovery Force action
/// needs.
pub(crate) const PROC_CONTROL_AUTHORITY: FixedAuthority =
    FixedAuthority(&[CapabilityId::PROC_CONTROL]);

/// Holds only the power capability the desktop's Restart and Shut Down rows
/// need.
pub(crate) const SYSTEM_POWER_AUTHORITY: FixedAuthority =
    FixedAuthority(&[CapabilityId::SYSTEM_POWER]);

/// A `sysinfo` transport that answers nothing.
///
/// Every query fails, so each sample degrades to its honest empty form —
/// which is exactly the state the service must keep running (and keep
/// publishing) in. Sampling fidelity itself is covered against the paging
/// fixture in the sampler's own tests.
pub(crate) struct DeadTransport;

impl Transport for DeadTransport {
    fn query(&self, _request: &[u8]) -> Result<Vec<u8>, Errno> {
        Err(Errno::NotFound)
    }
}

/// A wire-level process record for [`ProcessListTransport`], with the
/// ordinary defaults [`process_summary`] uses.
pub(crate) fn process_record(
    pid: u64,
    proc_id: ProcId,
    uid: u32,
    state: ProcessState,
    name: &[u8],
) -> ProcessRecord {
    ProcessRecord::new(
        pid,
        1,
        proc_id,
        ProcId::KERNEL,
        uid,
        uid,
        state,
        0,
        SchedPriority::Normal,
        0,
        0,
        0,
        0,
        name,
    )
    .expect("valid record")
}

/// A `sysinfo` transport that serves a fixed process list and refuses every
/// other query.
///
/// This is deliberately narrower than the sampler's own fixture: the
/// service tests that need it are exercising the service's own-identity
/// lookup against a real sampled row, not
/// the sampler's delta/degradation bookkeeping (covered in
/// `sample_tests.rs`), so CPU-time and memory-pressure stay honestly
/// unmeasured here.
pub(crate) struct ProcessListTransport {
    records: Vec<ProcessRecord>,
    requests: core::sync::atomic::AtomicUsize,
}

impl ProcessListTransport {
    pub(crate) fn new(records: Vec<ProcessRecord>) -> Self {
        Self {
            records,
            requests: core::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(crate) fn request_count(&self) -> usize {
        self.requests.load(core::sync::atomic::Ordering::Relaxed)
    }
}

impl Transport for ProcessListTransport {
    fn query(&self, request: &[u8]) -> Result<Vec<u8>, Errno> {
        self.requests
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        page_of(
            request,
            &[
                SysinfoQueryId::SELF_PROCESS_LIST,
                SysinfoQueryId::GLOBAL_PROCESS_LIST,
            ],
            &self.records,
            |record, out| out.extend_from_slice(&record.to_le_bytes()),
        )
    }
}

/// A `sysinfo` transport that serves one page of interface states and
/// refuses every other query.
pub(crate) struct NetStateTransport(pub(crate) Vec<NetInterfaceStateRecord>);

impl Transport for NetStateTransport {
    fn query(&self, request: &[u8]) -> Result<Vec<u8>, Errno> {
        page_of(
            request,
            &[SysinfoQueryId::NET_INTERFACE_STATE],
            &self.0,
            |record, out| out.extend_from_slice(&record.to_le_bytes()),
        )
    }
}

/// Answer a paged `request` for one of `queries` from `records`, at the
/// offset and limit it asks for; any other query is refused.
fn page_of<T>(
    request: &[u8],
    queries: &[SysinfoQueryId],
    records: &[T],
    encode: impl Fn(&T, &mut Vec<u8>),
) -> Result<Vec<u8>, Errno> {
    let header = SysinfoRequestHeader::from_bytes(request)?;
    if !queries.contains(&header.query) {
        return Err(Errno::NotFound);
    }
    let payload = &request[SysinfoRequestHeader::WIRE_LEN
        ..SysinfoRequestHeader::WIRE_LEN + header.payload_len as usize];
    let req = PageRequest::from_bytes(payload)?;
    let offset = req.offset as usize;
    let mut out = Vec::new();
    for record in records.iter().skip(offset).take(req.limit as usize) {
        encode(record, &mut out);
    }
    Ok(out)
}

/// A [`ServiceHost`] that records everything the service asked of it and
/// answers with whichever refusals the test configured.
///
/// It mirrors the production host's own bookkeeping where it matters: the
/// command mailbox joins the multiplexed wait when the service hears the
/// session's commands, and the window's event mailbox when the window opens,
/// leaving it when the window closes, so [`Self::armed`] is the real wait-set
/// membership and not a restatement of the expected answer.
pub(crate) struct RecordingHost {
    armed: Vec<WaitToken>,
    /// Windows created.
    pub(crate) opened: usize,
    /// Windows destroyed.
    pub(crate) closed: usize,
    /// Frames presented.
    pub(crate) presents: usize,
    /// The rectangles each present carried, in order — `None` for a present
    /// that named nothing at all.
    pub(crate) presented: Vec<Option<DamageList>>,
    /// Every menu the desktop was asked to open, with its anchor, in order.
    pub(crate) menus: Vec<(WindowRegion, AppMenu)>,
    /// Every restate asked for: the open, and the rows.
    pub(crate) restated: Vec<(u64, AppMenu)>,
    /// Refusal to answer a menu open with.
    pub(crate) menu_refusal: Option<Errno>,
    /// Every owner-directed request attempted, in order.
    pub(crate) requests: Vec<SwitchboardRequest>,
    /// Every summary publish attempted, in order.
    pub(crate) published: Vec<TraySummary>,
    /// Every machine report publish attempted, in order.
    pub(crate) reports: Vec<MachineReport>,
    /// Every network report published, in order.
    pub(crate) networks: Vec<NetworkReport>,
    /// The session's answers to the reports it was handed, not yet given to
    /// the service.
    pub(crate) answers: VecDeque<(Told, Result<(), Errno>)>,
    /// Refusal to answer a machine report with.
    pub(crate) report_refusal: Option<Errno>,
    /// Every signal attempted, in order.
    pub(crate) signals: Vec<(i64, Signal)>,
    /// Every scheduling level set, in order.
    pub(crate) priorities: Vec<(i64, SchedPriority)>,
    /// Every power transition attempted, in order.
    pub(crate) powered: Vec<PowerAction>,
    /// How many times the machine's end sound was asked for.
    pub(crate) end_cues: usize,
    /// The refusal [`ServiceHost::cue_end`] answers.
    pub(crate) cue_refusal: Option<Errno>,
    /// Whether the end sound's answer has come.
    pub(crate) end_over: bool,
    /// Every refusal stated, in order.
    pub(crate) refusals: Vec<(String, Errno)>,
    /// Every degradation noted, in order.
    pub(crate) degradations: Vec<DegradedField>,
    /// Refusal to answer a window create with.
    pub(crate) open_refusal: Option<Errno>,
    /// Refusal to answer a present with.
    pub(crate) present_refusal: Option<Errno>,
    /// Refusal to answer an owner-directed request with.
    pub(crate) request_refusal: Option<Errno>,
    /// Refusal to answer a publish with.
    pub(crate) publish_refusal: Option<Errno>,
    /// Refusal to answer a wait on the session's commands with.
    pub(crate) hear_refusal: Option<Errno>,
    /// Refusal to answer a network report with.
    pub(crate) network_refusal: Option<Errno>,
    /// Refusal to answer a signal with.
    pub(crate) signal_refusal: Option<Errno>,
    /// Refusal to answer a priority lowering with.
    pub(crate) priority_refusal: Option<Errno>,
    /// Refusal to answer a power transition with.
    pub(crate) power_refusal: Option<Errno>,
    /// The client bounds a present would use while a window is open, as
    /// `(left, top, width, height)`. Tests mutate this directly to
    /// simulate a resize.
    pub(crate) bounds: (i32, i32, u32, u32),
    /// The theme a paint would use. Tests replace it to stand in for a
    /// desktop appearance change.
    pub(crate) theme: Theme,
    /// The scale a paint would use. Tests replace it to stand in for a
    /// density change.
    pub(crate) scale: Scale,
    /// Whether the window's frame region still holds its pixels. A test sets
    /// this to stand in for a session that released them.
    pub(crate) attached: bool,
}

impl RecordingHost {
    /// A host that accepts everything, with no window open.
    pub(crate) fn new() -> Self {
        Self {
            armed: required_members(false, false),
            opened: 0,
            closed: 0,
            presents: 0,
            presented: Vec::new(),
            menus: Vec::new(),
            restated: Vec::new(),
            menu_refusal: None,
            requests: Vec::new(),
            published: Vec::new(),
            reports: Vec::new(),
            networks: Vec::new(),
            answers: VecDeque::new(),
            report_refusal: None,
            signals: Vec::new(),
            priorities: Vec::new(),
            powered: Vec::new(),
            end_cues: 0,
            cue_refusal: None,
            end_over: false,
            refusals: Vec::new(),
            degradations: Vec::new(),
            open_refusal: None,
            present_refusal: None,
            request_refusal: None,
            publish_refusal: None,
            hear_refusal: None,
            network_refusal: None,
            signal_refusal: None,
            priority_refusal: None,
            power_refusal: None,
            bounds: (0, 0, 600, 400),
            theme: Theme::dark(),
            scale: Scale::ONE,
            attached: true,
        }
    }

    /// The wait-set members currently armed.
    pub(crate) fn armed(&self) -> &[WaitToken] {
        &self.armed
    }

    /// The surface a present would be shaped as, from the client bounds a
    /// test set — so a recorded damage rectangle is clipped exactly as the
    /// production host would clip it.
    fn mode(&self) -> DisplayMode {
        DisplayMode {
            width_px: self.bounds.2,
            height_px: self.bounds.3,
            stride_bytes: self.bounds.2.saturating_mul(4),
            format: DisplayFormat::Rgba8888,
        }
    }

    /// The rectangles the last present carried, or `None` when it named
    /// nothing or nothing has been presented.
    pub(crate) fn last_presented(&self) -> Option<DamageList> {
        self.presented.last().copied().flatten()
    }

    /// The box around [`Self::last_presented`].
    pub(crate) fn last_presented_rect(&self) -> Option<DamageRect> {
        self.last_presented().map(|parts| parts.bounds())
    }

    /// The actions whose refusals were stated, in order.
    pub(crate) fn refused_actions(&self) -> Vec<&str> {
        self.refusals
            .iter()
            .map(|(action, _)| action.as_str())
            .collect()
    }
}

impl ServiceHost for RecordingHost {
    fn open_window(&mut self) -> Result<(), Errno> {
        if let Some(refusal) = self.open_refusal {
            return Err(refusal);
        }
        self.opened += 1;
        self.armed.push(WaitToken::WindowEvent);
        Ok(())
    }

    fn close_window(&mut self) -> Result<(), Errno> {
        self.closed += 1;
        self.armed.retain(|token| *token != WaitToken::WindowEvent);
        Ok(())
    }

    fn present(
        &mut self,
        _panel: &mut Switchboard,
        repaint: Repaint,
        damage: &Region,
    ) -> Result<(), Errno> {
        if let Some(refusal) = self.present_refusal {
            return Err(refusal);
        }
        self.presents += 1;
        self.presented
            .push(present_damage_list(&self.mode(), repaint, damage));
        Ok(())
    }

    /// Accepts every open as the next id, one-based like the session's, or
    /// answers the configured refusal and records nothing.
    fn open_menu(&mut self, anchor: WindowRegion, menu: &AppMenu) -> Result<u64, Errno> {
        if let Some(refusal) = self.menu_refusal {
            return Err(refusal);
        }
        self.menus.push((anchor, *menu));
        Ok(u64::try_from(self.menus.len()).unwrap_or(u64::MAX))
    }

    fn restate_menu(&mut self, open_id: u64, menu: &AppMenu) -> Result<(), Errno> {
        self.restated.push((open_id, *menu));
        Ok(())
    }

    fn tell(&mut self, report: Report) -> bool {
        let refusal = match &report {
            Report::Summary(summary) => {
                self.published.push(*summary);
                self.publish_refusal
            }
            Report::Machine(report) => {
                self.reports.push(MachineReport::clone(report));
                self.report_refusal
            }
            Report::Network(report) => {
                self.networks.push(**report);
                self.network_refusal
            }
            Report::Request(request, _) => {
                self.requests.push(*request);
                self.request_refusal
            }
        };
        self.answers
            .push_back((report.told(), refusal.map_or(Ok(()), Err)));
        true
    }

    fn hear_commands(&mut self) -> Result<(), Errno> {
        if let Some(refusal) = self.hear_refusal {
            return Err(refusal);
        }
        self.armed.push(WaitToken::Command);
        Ok(())
    }

    fn signal(&mut self, pid: i64, signal: Signal) -> Result<(), Errno> {
        self.signals.push((pid, signal));
        self.signal_refusal.map_or(Ok(()), Err)
    }

    fn set_priority(&mut self, pid: i64, level: SchedPriority) -> Result<(), Errno> {
        self.priorities.push((pid, level));
        self.priority_refusal.map_or(Ok(()), Err)
    }

    fn power(&mut self, action: PowerAction) -> Result<(), Errno> {
        self.powered.push(action);
        self.power_refusal.map_or(Ok(()), Err)
    }

    fn cue_end(&mut self) -> Result<(), Errno> {
        self.end_cues += 1;
        self.cue_refusal.map_or(Ok(()), Err)
    }

    fn end_sound_over(&mut self) -> bool {
        self.end_over
    }

    fn report_refusal(&mut self, action: &str, refusal: Errno) {
        self.refusals.push((action.to_string(), refusal));
    }

    fn layout(&self) -> Option<PanelLayout<'_>> {
        if !self.armed.contains(&WaitToken::WindowEvent) || !self.attached {
            return None;
        }
        Some(PanelLayout {
            bounds: Rect::new(self.bounds.0, self.bounds.1, self.bounds.2, self.bounds.3),
            scale: self.scale,
            theme: &self.theme,
            font: BitmapFont::console(),
        })
    }

    fn note_degradation(&mut self, field: DegradedField) {
        self.degradations.push(field);
    }
}
