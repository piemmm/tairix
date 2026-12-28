//! The service's outside world in one seam ([`ServiceHost`]) and the body
//! of its run loop ([`Service`]).
//!
//! One cycle is: ask for a sample of the live system once one is due and,
//! as it lands, derive the tray summary, record the meter readings, rebuild
//! the overview model, and publish the summary when it is worth publishing.
//! The panel is refreshed on every cycle and the summary is published on every
//! cycle — **whether or not a window is open**. The window is an optional view
//! onto a monitor that never stops monitoring; closing it removes a view,
//! never a duty.
//!
//! While the desktop's System Monitor screensaver watches, each cycle also
//! publishes the machine report it draws, and the first goes out the moment
//! the watch begins, from the sample already in hand.
//!
//! The loop *body* lives here rather than in the `Run` binary so it is
//! exercised on the host against the same fake `sysinfo` transport the
//! sampler already uses plus a recording [`ServiceHost`]. What waits on
//! another service — the sample itself, each report — is an
//! [`errand`](crate::errand) the loop hands off, so nothing here holds the
//! window from its next frame. What is left in the binary is wiring: learning
//! its own identity, binding its mailboxes, carrying the errands out, arming
//! the one multiplexed wait, translating window events, and painting.

use alloc::boxed::Box;

use tairix_abi::switchboard_ipc::{NetworkReport, SwitchboardCommand, TraySummary};
use tairix_abi::window_ipc::{AppMenu, WindowRegion};
use tairix_abi::{CapabilityId, CapabilityQuery, Errno, PowerAction, SchedPriority, Signal};
use tairix_font::BitmapFont;
use tairix_geometry::{Rect, Region, Scale};
use tairix_log::EventId;
use tairix_theme::Theme;
use tairix_window::Repaint;

use crate::derive::{derive_summary, Hysteresis};
use crate::errand::{Ask, Reading, Report, Taken, Told};
use crate::machine::machine_report;
use crate::model::{build_model, OwnerBundles, RollingMeters, SessionReport};
use crate::panel::{Panel, PANEL_TITLE};
use crate::publish::Publisher;
use crate::sample::{DegradedField, Sample};
use crate::view::Switchboard;

/// Consecutive faulty publish attempts after which the service gives up
/// rather than retrying forever.
///
/// A session that has simply not drained its queue yet is not counted: see
/// [`Service::told`].
pub const MAX_CONSECUTIVE_PUBLISH_FAILURES: u32 = 5;

/// The layout inputs a paint would use right now: the window's client
/// bounds, the render scale, the active theme, and the text font.
///
/// A fresh reading is adopted into the composition against the very frame it
/// will next be drawn in, so the sections can report the instruments and rows
/// that moved rather than the client. Only the host holds these — the theme
/// registry and the desktop are its — so they come back through the seam
/// rather than being cached here, where a stale copy would resolve a
/// rectangle against geometry the window no longer has.
#[derive(Copy, Clone, Debug)]
pub struct PanelLayout<'a> {
    /// The window's client area.
    pub bounds: Rect,
    /// The active render scale.
    pub scale: Scale,
    /// The active theme.
    pub theme: &'a Theme,
    /// The text font the panel draws with.
    pub font: BitmapFont,
}

/// Everything outside this process the service reaches for, in one seam.
///
/// The production implementation lives in the service's `Run` binary; the
/// host tests drive a recording fake. Every method reports its own typed
/// refusal rather than ending the program: a refused optional action is an
/// answer, not a fatal error, and only [`Service::told`] decides that a
/// refusal is terminal.
pub trait ServiceHost {
    /// Create the overview window and arm its event mailbox in the
    /// service's single multiplexed wait, so a window event wakes the very
    /// park the sample deadline and the command mailbox already share.
    ///
    /// # Errors
    ///
    /// The session's or the kernel's typed refusal. The panel stays closed
    /// and the service keeps sampling headlessly.
    fn open_window(&mut self) -> Result<(), Errno>;

    /// Destroy the open window and disarm its event mailbox from that wait,
    /// so a closed window's channel is never left armed.
    ///
    /// # Errors
    ///
    /// The session's or the kernel's typed refusal.
    fn close_window(&mut self) -> Result<(), Errno>;

    /// Paint `panel` into the open window's retained surface and present
    /// what `repaint` and `damage` name.
    ///
    /// A [`Repaint::Reported`] present redraws and copies only the
    /// rectangle the round's controls reported; the surface is retained for
    /// the life of the window, so every pixel outside it is the one already
    /// on screen. An empty report, or [`Repaint::Whole`], covers the window.
    ///
    /// # Errors
    ///
    /// The session's typed refusal, or a surface that could not be built.
    fn present(
        &mut self,
        panel: &mut Switchboard,
        repaint: Repaint,
        damage: &Region,
    ) -> Result<(), Errno>;

    /// The layout inputs a paint would use right now, or `None` while no
    /// window is open or its region holds no pixels: a refresh with no frame
    /// to report against draws the client whole instead.
    fn layout(&self) -> Option<PanelLayout<'_>>;

    /// Ask the desktop to open `menu` for the open window, hanging at
    /// `anchor` in that window's own client pixels, answering the open id its
    /// one `MenuClosed` will name.
    ///
    /// # Errors
    ///
    /// The session's typed refusal — no window open, or no menu service — or
    /// a transport failure. The menu is incidental, so the caller states it
    /// and carries on.
    fn open_menu(&mut self, anchor: WindowRegion, menu: &AppMenu) -> Result<u64, Errno>;

    /// Show `menu` in the open window's chain `open_id` from now on, under
    /// the open's own revision: each row id names one command in every
    /// statement of a task menu.
    ///
    /// # Errors
    ///
    /// As [`Self::open_menu`].
    fn restate_menu(&mut self, open_id: u64, menu: &AppMenu) -> Result<(), Errno>;

    /// Hand `report` off to the desktop session's Switchboard endpoint,
    /// answering whether it was taken: the session's own answer lands later,
    /// and comes back through [`Service::told`].
    fn tell(&mut self, report: Report) -> bool;

    /// Wait on the session's commands from now on: it has answered, so its
    /// commands can be told from anyone else's. Until then they stay in the
    /// mailbox, since one taken sooner would have to be dropped.
    ///
    /// # Errors
    ///
    /// The kernel's refusal of the wait.
    fn hear_commands(&mut self) -> Result<(), Errno>;

    /// Deliver `signal` to the process `pid`.
    ///
    /// # Errors
    ///
    /// The kernel's typed refusal — notably a target this service holds no
    /// authority over.
    fn signal(&mut self, pid: i64, signal: Signal) -> Result<(), Errno>;

    /// Set the process `pid`'s time-shared scheduling level to `level`.
    ///
    /// # Errors
    ///
    /// The kernel's typed refusal — notably a target this service holds no
    /// authority over.
    fn set_priority(&mut self, pid: i64, level: SchedPriority) -> Result<(), Errno>;

    /// Ask the kernel to move the machine to the power state `action`
    /// names.
    ///
    /// The service checks its own authority before calling this, and the
    /// kernel checks the caller's again on the far side of the trap: this
    /// seam marshals the request, it never stands in for either check.
    ///
    /// # Errors
    ///
    /// The kernel's typed refusal — a caller without the power capability,
    /// or a platform with no primitive for the requested transition. A
    /// successful power-off never returns at all.
    fn power(&mut self, action: PowerAction) -> Result<(), Errno>;

    /// Ask for the machine's end sound, answered once it has played out or
    /// its bounded wait has passed.
    ///
    /// # Errors
    ///
    /// The post's refusal: no sound authority to ask.
    fn cue_end(&mut self) -> Result<(), Errno>;

    /// Collect the sound authority's answers, answering whether the end
    /// sound's has come — played out, refused, or given up on.
    fn end_sound_over(&mut self) -> bool;

    /// State, in plain words, that `action` was refused with `refusal`.
    ///
    /// The service keeps running: the user is told which action did not
    /// happen and why, and the panel is left showing what is still true.
    fn report_refusal(&mut self, action: &str, refusal: Errno);

    /// State, once, that `field` has degraded to its honest empty value.
    fn note_degradation(&mut self, field: DegradedField);
}

/// What the run loop must do after the session answered a report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CycleOutcome {
    /// Keep running: park until the next thing that must happen.
    Continue,
    /// Stop cleanly: nothing is bound to the session's Switchboard
    /// endpoint, so there is no session to report to.
    SessionUnbound,
    /// Stop abnormally: the session is there and refused this instance's
    /// identity, so it is orphaned (a session restart left it behind).
    ///
    /// Unlike [`Self::SessionUnbound`] this is not a service running out of
    /// purpose — it has been told it is an impostor, which it cannot be if
    /// the session launched it. Ending quietly would hide a fault behind a
    /// window that simply disappears, so the loop states the reason and
    /// exits non-zero.
    SessionRefused,
    /// Stop: [`MAX_CONSECUTIVE_PUBLISH_FAILURES`] publish attempts in a row
    /// failed for a reason that is neither of the clean ones above nor mere
    /// back-pressure.
    PublishFailed,
    /// Stop: the session's commands cannot be waited on, and nothing else
    /// opens the panel.
    Deaf,
}

/// The reports the session was handed and has not answered. It is handed no
/// other of the same kind meanwhile: the next sample offers what still differs.
#[derive(Clone, Debug, Default)]
struct Telling {
    summary: Option<TraySummary>,
    machine: Option<Watch>,
    network: Option<NetworkReport>,
}

/// Which watch a machine report was for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Watch {
    /// The last one asked for.
    Latest,
    /// One another has followed: the session's answer says nothing of that.
    Earlier,
}

/// What of the system is still to be read.
#[derive(Copy, Clone, Debug, Default)]
struct Unread {
    /// A reading asked for has still to land.
    out: bool,
    /// The interfaces moved since a reading was last asked for.
    network: bool,
}

/// Where the network report stands with the session.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum NetworkOffer {
    /// The session holds the report the readings make.
    Settled,
    /// The readings moved, or back-pressure held the report back: offer it
    /// at the next sample.
    Pending,
    /// The session refused the report and the refusal was stated: offer it
    /// at the next sample, stating nothing more until it is taken.
    Refused,
}

impl NetworkOffer {
    /// The interface readings moved, so the report may no longer be the
    /// session's.
    fn readings_moved(&mut self) {
        if *self == Self::Settled {
            *self = Self::Pending;
        }
    }
}

/// Log event for [`CycleOutcome::SessionRefused`].
///
/// A desktop-launched service writes `stderr` to nowhere a user will look,
/// so the one place the reason for stopping can still be found is the log.
pub const SESSION_REFUSED: EventId = EventId(31_000);

/// The Switchboard service: the derived tray summary's hysteresis, the publish
/// gate, the rolling meter readings, and the optional overview panel.
pub struct Service {
    hysteresis: Hysteresis,
    publisher: Publisher,
    telling: Telling,
    meters: RollingMeters,
    last_sample: Sample,
    /// Whether `last_sample` is a sample this service took, rather than the
    /// empty one it starts with: an empty sample reads as a machine with no
    /// tasks, which a report must never claim.
    sampled: bool,
    /// Whether a System Monitor screensaver is watching.
    watching: bool,
    /// Whether the session's commands are waited on.
    hears: bool,
    /// The network report the interfaces last read make.
    network: NetworkReport,
    /// The one the session last took, so an unchanged one is not sent again.
    network_taken: Option<NetworkReport>,
    /// Where the network report stands with the session. Pending at start, so
    /// an instance that may not read the interfaces still says so once.
    network_offer: NetworkOffer,
    /// The power transition waiting on the machine's end sound.
    pending_power: Option<PowerAction>,
    /// Which bundle each window owner was launched from, as the session has
    /// reported it — the one fact the process list cannot carry.
    bundles: OwnerBundles,
    /// The account root this service runs as, read once from its own
    /// environment: what lets a task loaded from this user's own program store
    /// draw that bundle's icon.
    home: Option<alloc::string::String>,
    /// The uid this service runs as, attested by the kernel: whose tasks a
    /// machine report calls the user's own.
    uid: Option<u32>,
    panel: Panel,
    next_sample_ns: u64,
    unread: Unread,
}

impl Service {
    /// A fresh service owned by the process `self_pid` running as `uid`, with
    /// a closed panel whose model already reflects what `authority` allows.
    #[must_use]
    pub fn new(
        self_pid: u64,
        (home, uid): (Option<alloc::string::String>, Option<u32>),
        authority: &dyn CapabilityQuery,
    ) -> Self {
        let last_sample = Sample::default();
        let mut meters = RollingMeters::new();
        let bundles = OwnerBundles::new();
        let model = build_model(
            PANEL_TITLE,
            home.as_deref(),
            &last_sample,
            &SessionReport::HEALTHY,
            &bundles,
            &mut meters,
            authority,
        );
        Self {
            panel: Panel::new(self_pid, model),
            hysteresis: Hysteresis::new(),
            publisher: Publisher::new(),
            telling: Telling::default(),
            meters,
            last_sample,
            sampled: false,
            watching: false,
            hears: false,
            network: NetworkReport::UNMEASURED,
            network_taken: None,
            network_offer: NetworkOffer::Pending,
            pending_power: None,
            bundles,
            home,
            uid,
            next_sample_ns: 0,
            unread: Unread::default(),
        }
    }

    /// The overview panel, for the run loop to route window input into.
    pub fn panel_mut(&mut self) -> &mut Panel {
        &mut self.panel
    }

    /// The overview panel.
    #[must_use]
    pub const fn panel(&self) -> &Panel {
        &self.panel
    }

    /// The reading to ask for at `now_ns`, if any: a sample once one is due, or
    /// the interfaces alone where they moved before then. None while the last
    /// is still being taken, so a slow service is asked once however long it
    /// takes, and an input or command wake never re-queries the system.
    ///
    /// [`Self::asked`] once it is handed off.
    #[must_use]
    pub fn wanted(&self, now_ns: u64) -> Option<Ask> {
        let sample = now_ns >= self.next_sample_ns;
        let Unread { out, network } = self.unread;
        (!out && (sample || network)).then_some(Ask {
            now_ns,
            sample,
            network_moved: network,
        })
    }

    /// The reading `ask` was handed off.
    pub fn asked(&mut self, ask: Ask) {
        self.unread.out = true;
        if ask.network_moved {
            self.unread.network = false;
        }
        if ask.sample {
            self.next_sample_ns =
                crate::schedule::advance_deadline(self.next_sample_ns, ask.now_ns);
        }
    }

    /// The network notice moved: the interfaces are read again now, rather
    /// than at the next sample.
    pub fn network_moved(&mut self) {
        self.unread.network = true;
    }

    /// Adopt `reading`, landed at `now_ns`: derive, record, rebuild the panel,
    /// and publish what the gates let through.
    ///
    /// A sample is adopted and published whether or not a window is open or
    /// shown, so neither stops the tray summary from being published; the
    /// panel's model is built only for a window the desktop shows.
    pub fn read(
        &mut self,
        host: &mut dyn ServiceHost,
        reading: Reading,
        now_ns: u64,
        authority: &dyn CapabilityQuery,
    ) {
        self.unread.out = false;
        if let Some(report) = reading.network {
            self.network = *report;
            self.network_offer.readings_moved();
        }
        match reading.taken {
            Taken::Sample(sample) => {
                self.adopt_sample(host, *sample, now_ns, authority);
                self.publish_network(host);
                if self.watching {
                    self.publish_machine(host);
                }
            }
            Taken::Network {
                facts,
                state,
                degradations,
            } => {
                for field in &degradations {
                    host.note_degradation(*field);
                }
                self.last_sample.net_facts = facts;
                self.last_sample.net_state = state;
                self.rebuild_if_shown(host, authority);
                self.publish_network(host);
            }
        }
    }

    fn adopt_sample(
        &mut self,
        host: &mut dyn ServiceHost,
        sample: Sample,
        now_ns: u64,
        authority: &dyn CapabilityQuery,
    ) {
        for field in &sample.degradations {
            host.note_degradation(*field);
        }
        let mut summary = derive_summary(&sample, &mut self.hysteresis);
        // The desktop's Restart and Shut Down rows are only offered when a
        // process has said it can actually perform them, so the flag is a
        // live re-read of this service's own capability rather than a value
        // cached at start-up: an authority dropped since then stops being
        // advertised on the very next publish.
        summary.power_capable = authority.holds(CapabilityId::SYSTEM_POWER);
        // Folded in before the rows are built, so each row reads the disk
        // rate and CPU history this sample produced.
        self.meters
            .record(&sample, self.hysteresis, self.panel.session_report());
        self.last_sample = sample;
        self.sampled = true;
        // The reported owners follow the machine, not the history of it: an
        // owner the live process list no longer names is dropped here rather
        // than kept until some later prune.
        self.bundles.retain_live(&self.last_sample.processes);
        // Nobody would see a model built for a window closed or hidden; the
        // one it shows next is built when it is.
        self.rebuild_if_shown(host, authority);
        self.publish_summary(host, summary, now_ns);
    }

    /// Publish the network report the interfaces in hand make, when they
    /// moved and it is not the one the session already holds.
    fn publish_network(&mut self, host: &mut dyn ServiceHost) {
        if self.network_offer == NetworkOffer::Settled || self.telling.network.is_some() {
            return;
        }
        if self.network_taken == Some(self.network) {
            self.network_offer = NetworkOffer::Settled;
            return;
        }
        if host.tell(Report::Network(Box::new(self.network))) {
            self.telling.network = Some(self.network);
        }
    }

    /// Publish `summary` when the gate says it is worth publishing.
    fn publish_summary(&mut self, host: &mut dyn ServiceHost, summary: TraySummary, now_ns: u64) {
        if self.telling.summary.is_some() {
            return;
        }
        if let Some(offered) = self.publisher.offer(summary, now_ns) {
            self.telling.summary = host.tell(Report::Summary(offered)).then_some(offered);
        }
    }

    /// The session answered the report `told`, or could not be asked: read
    /// what the run loop does next from it.
    ///
    /// A full queue ([`Errno::WouldBlock`]) is the session not having drained
    /// it yet, not a fault of this instance and not evidence there is no
    /// session: the report still differs from the last one taken, so the next
    /// sample offers it again. Counting that towards the give-up budget let a
    /// desktop that was merely busy for a few seconds kill the monitor
    /// watching it, and nothing restarts one.
    pub fn told(
        &mut self,
        host: &mut dyn ServiceHost,
        told: Told,
        answer: Result<(), Errno>,
    ) -> CycleOutcome {
        match told {
            Told::Summary => return self.summary_told(host, answer),
            Told::Machine => self.machine_told(host, answer),
            Told::Network => self.network_told(host, answer),
            Told::Request(action) => {
                if let Err(refusal) = answer {
                    host.report_refusal(action, refusal);
                }
            }
        }
        CycleOutcome::Continue
    }

    fn summary_told(
        &mut self,
        host: &mut dyn ServiceHost,
        answer: Result<(), Errno>,
    ) -> CycleOutcome {
        let told = self.telling.summary.take();
        match answer {
            Ok(()) => {
                if let Some(summary) = told {
                    self.publisher.record_ack(summary);
                }
                if !self.hears && host.hear_commands().is_err() {
                    return CycleOutcome::Deaf;
                }
                self.hears = true;
                CycleOutcome::Continue
            }
            Err(Errno::NotFound) => CycleOutcome::SessionUnbound,
            Err(Errno::PermissionDenied) => CycleOutcome::SessionRefused,
            Err(Errno::WouldBlock) => CycleOutcome::Continue,
            Err(_) => {
                if self.publisher.record_failure() >= MAX_CONSECUTIVE_PUBLISH_FAILURES {
                    CycleOutcome::PublishFailed
                } else {
                    CycleOutcome::Continue
                }
            }
        }
    }

    /// A report the session took settles it, unless the interfaces moved
    /// meanwhile: the one they make now then follows at once. One it did not
    /// take stays pending for the next sample, a refusal stated once until one
    /// is taken.
    fn network_told(&mut self, host: &mut dyn ServiceHost, answer: Result<(), Errno>) {
        let told = self.telling.network.take();
        match answer {
            Ok(()) => {
                self.network_taken = told;
                self.network_offer = NetworkOffer::Pending;
                self.publish_network(host);
            }
            Err(Errno::WouldBlock) => {}
            Err(refusal) => {
                if self.network_offer != NetworkOffer::Refused {
                    host.report_refusal("publish the network report", refusal);
                }
                self.network_offer = NetworkOffer::Refused;
            }
        }
    }

    /// Stop watching once the session answers that no screensaver watches any
    /// more. The report is an optional view, so any other refusal stops it too
    /// — stated, never retried — while the tray summary keeps its own publish
    /// and its own failure budget untouched.
    ///
    /// An answer to an earlier watch ends no later one, which is sent its own
    /// first report now.
    fn machine_told(&mut self, host: &mut dyn ServiceHost, answer: Result<(), Errno>) {
        if self.telling.machine.take() == Some(Watch::Earlier) {
            if self.watching {
                self.publish_machine(host);
            }
            return;
        }
        match answer {
            Ok(()) | Err(Errno::WouldBlock) => {}
            Err(Errno::BrokenPipe) => self.watching = false,
            Err(refusal) => {
                self.watching = false;
                host.report_refusal("publish the machine report", refusal);
            }
        }
    }

    /// The relative timeout, in nanoseconds, to park the service until its
    /// next sample is due, adopting the deadline that wait is taken against.
    ///
    /// The deadline [`asked`](Self::asked) set was anchored to the clock as it
    /// stood *before* that sample's work, so a sample whose own cost reached
    /// the period leaves it already spent. Re-anchoring here — against the
    /// reading the loop is actually about to park on — is what stops an
    /// expensive sample from re-firing immediately and indefinitely.
    #[must_use]
    pub fn wait_timeout_ns(&mut self, now_ns: u64) -> u64 {
        let (deadline, timeout) = crate::schedule::park_until(self.next_sample_ns, now_ns);
        self.next_sample_ns = deadline;
        timeout
    }

    /// Apply one authenticated command from the desktop session.
    ///
    /// A fresh report from the session — which owners are unresponsive, or
    /// what its last frame cost — is rebuilt into the model from the sample
    /// already in hand rather than leaving the *open* panel stale until the
    /// next cycle. While the panel is closed the report is adopted and
    /// nothing is rebuilt for it: with no window there is nothing a rebuild
    /// could reach, and the `OpenPanel` arm below rebuilds before creating
    /// one, so the same page is shown for a fraction of the work.
    pub fn command(
        &mut self,
        host: &mut dyn ServiceHost,
        command: SwitchboardCommand,
        authority: &dyn CapabilityQuery,
    ) {
        match command {
            // Rebuilt *before* the window is created, because that creation
            // reads the model: this is where every report adopted while the
            // panel was closed is folded in, so a panel opening now shows
            // them rather than waiting for the next cycle.
            SwitchboardCommand::OpenPanel { section } => {
                self.rebuild(host, authority);
                self.panel.open_section(host, section);
            }
            SwitchboardCommand::SeatReport { report } => {
                self.panel.set_seat_report(report);
                self.rebuild_if_shown(host, authority);
            }
            SwitchboardCommand::FrameReport { report } => {
                self.panel.set_frame_report(report);
                self.rebuild_if_shown(host, authority);
            }
            SwitchboardCommand::OwnerBundle { owner, bundle } => {
                self.bundles.record(owner, bundle.as_str());
                self.rebuild_if_shown(host, authority);
            }
            SwitchboardCommand::Power { action } => self.power(host, action, authority),
            // The screensaver has nothing to draw until a report lands, so the
            // first is the sample already in hand rather than one a period on.
            SwitchboardCommand::WatchMachine { watch } => {
                self.watching = watch;
                if watch {
                    self.telling.machine = self.telling.machine.map(|_| Watch::Earlier);
                    if self.sampled {
                        self.publish_machine(host);
                    }
                }
            }
        }
    }

    /// Publish the machine report the sample in hand makes.
    fn publish_machine(&mut self, host: &mut dyn ServiceHost) {
        if self.telling.machine.is_some() {
            return;
        }
        let report = machine_report(
            &self.last_sample,
            &self.meters,
            &self.panel.session_report().seat,
            self.uid,
        );
        self.telling.machine = host
            .tell(Report::Machine(Box::new(report)))
            .then_some(Watch::Latest);
    }

    /// Whether a System Monitor screensaver is watching.
    #[must_use]
    pub const fn is_watched(&self) -> bool {
        self.watching
    }

    /// Move the machine to the power state `action` names, under this
    /// service's own authority.
    ///
    /// The desktop session relays the user's confirmed choice but holds no
    /// power authority itself, so the check belongs here, before anything is
    /// asked of the kernel. A service that does not hold the capability
    /// states the refusal and leaves the machine running rather than
    /// attempting a call it knows will be denied, and the kernel checks
    /// again regardless. Either way the user is told which transition did
    /// not happen.
    ///
    /// A granted transition first plays the machine's end sound out, within
    /// its bound ([`Self::end_sound_answered`]); one asked for again while it
    /// plays takes the later choice without asking twice, and a machine that
    /// cannot ask for the sound transitions at once.
    ///
    /// A granted power-off or restart never returns; a refusal from the
    /// kernel (an unsupported platform primitive, say) is stated like any
    /// other and the service keeps running.
    fn power(
        &mut self,
        host: &mut dyn ServiceHost,
        action: PowerAction,
        authority: &dyn CapabilityQuery,
    ) {
        if !authority.holds(CapabilityId::SYSTEM_POWER) {
            host.report_refusal(power_phrase(action), Errno::PermissionDenied);
            return;
        }
        if self.pending_power.replace(action).is_none() && host.cue_end().is_err() {
            self.power_now(host);
        }
    }

    /// The sound authority answered: move to the waiting power state once
    /// the machine's end sound is over.
    pub fn end_sound_answered(&mut self, host: &mut dyn ServiceHost) {
        if host.end_sound_over() {
            self.power_now(host);
        }
    }

    fn power_now(&mut self, host: &mut dyn ServiceHost) {
        let Some(action) = self.pending_power.take() else {
            return;
        };
        if let Err(refusal) = host.power(action) {
            host.report_refusal(power_phrase(action), refusal);
        }
    }

    /// Rebuild the live model only when the panel is actually showing.
    ///
    /// A rebuild is not a cheap thing to do per report — [`build_model`]
    /// walks every sampled process and allocates a row, a name and a history
    /// for each — and with the panel closed it buys nothing: the model it
    /// stores is read only on paths that require an open window, and
    /// [`Service::read`] rebuilds it from a fresh sample within one sample
    /// period regardless.
    ///
    /// Nothing is lost by waiting: the panel cannot open without going
    /// through [`Service::command`]'s `OpenPanel` arm, which rebuilds first,
    /// so the first frame a user sees already carries every report that
    /// arrived while they were not looking.
    fn rebuild_if_shown(&mut self, host: &mut dyn ServiceHost, authority: &dyn CapabilityQuery) {
        if self.panel.is_on_show() {
            self.rebuild(host, authority);
        }
    }

    /// Adopt whether the desktop shows the window, building the model it
    /// shows again once it does: none was built for it meanwhile.
    pub fn set_shown(
        &mut self,
        host: &mut dyn ServiceHost,
        authority: &dyn CapabilityQuery,
        shown: bool,
    ) {
        let was = self.panel.is_on_show();
        self.panel.set_shown(shown);
        if !was {
            self.rebuild_if_shown(host, authority);
        }
    }

    /// Rebuild the live model from the sample and meter state in hand and
    /// hand it to the panel, which re-renders only if it actually changed.
    fn rebuild(&mut self, host: &mut dyn ServiceHost, authority: &dyn CapabilityQuery) {
        let session = *self.panel.session_report();
        let model = build_model(
            PANEL_TITLE,
            self.home.as_deref(),
            &self.last_sample,
            &session,
            &self.bundles,
            &mut self.meters,
            authority,
        );
        self.panel.refresh(host, model);
    }
}

/// Name a power transition the way a refusal notice reads it: "could not
/// power the machine off", "could not restart the machine".
///
/// [`PowerAction::name`] is the stable log spelling, which does not fit an
/// English sentence; this is the sentence form and the only place it is
/// written.
const fn power_phrase(action: PowerAction) -> &'static str {
    match action {
        PowerAction::PowerOff => "power the machine off",
        PowerAction::Restart => "restart the machine",
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
