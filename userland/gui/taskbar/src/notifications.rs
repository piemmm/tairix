//! The notification area: persistent status signals and transient
//! notifications, immediately before the clock and the reserved Switchboard
//! slot.
//!
//! The area holds two distinct things. The **status signals** are the
//! persistent tray glyphs (network, volume, battery); each names a
//! [`StatusKind`] the renderer draws as a calm glyph resolved from the loaded
//! `/System/Graphics` icon set. The **transient notifications** are the
//! short, severity-ranked messages a producer service raises and clears over
//! the notification IPC (`plans/NEW-TASKBAR.md` T8); the session relays each
//! into this model keyed to the producer's kernel-attested identity, and the
//! taskbar presents them as shared `lib/controls` notification cards.
//!
//! A notification leaves by itself once it has had time to be read: long
//! enough to be noticed, and longer for each character it shows. Only a card
//! in the popover, on a desktop on screen, is being read, and a pointer
//! resting on the popover holds every card. A critical one stays until it is
//! dismissed.
//!
//! The model holds no authority and performs no I/O: the session owns the
//! live feed (status signals from the tray-signal feed; notifications from
//! the notification IPC) and hands it to the taskbar, exactly as it feeds the
//! application strip and the program library. Nor does it read a clock: the
//! session steps it, and asks when the next step is due.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::time::{NANOS_PER_MILLI, NANOS_PER_SEC_U64};
use tairix_abi::{BundleId, Errno, ProcId};
use tairix_geometry::{Point, Rect, Scale};
use tairix_icon::IconKind;
use tairix_theme::{Fade, MotionInteraction, MotionTheme};

pub use tairix_abi::notify_ipc::NotifySeverity;
use tairix_abi::sound_cue::SoundEvent;

use crate::layout::NotificationsLayout;
use crate::surfacing::Surfacing;

/// What raising a notification did.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Raised {
    /// A notification not showing before is shown.
    Shown,
    /// One showing under the same key took the new content.
    Replaced,
    /// Byte-identical content was raised again: nothing moved.
    Unchanged,
}

impl Raised {
    /// Whether the shown set changed.
    #[must_use]
    pub const fn changed(self) -> bool {
        !matches!(self, Self::Unchanged)
    }
}

/// The sound a newly shown notification makes: the soft chime for one that
/// informs, escalated for one that warns or reports a failure. An update in
/// place makes none, so a producer reporting progress is not heard each step.
#[must_use]
pub const fn arrival_sound(severity: NotifySeverity) -> SoundEvent {
    match severity {
        NotifySeverity::Info | NotifySeverity::Success => SoundEvent::Notification,
        NotifySeverity::Warning => SoundEvent::Warning,
        NotifySeverity::Critical => SoundEvent::Error,
    }
}

/// Most notifications the area holds at once.
///
/// A containment bound: a producer is any program of the user's, so an
/// unbounded area would let one grow the session without limit. A raise past
/// it is refused, never made room for by dropping another source's notice.
pub const NOTIFICATIONS_MAX: usize = 32;

/// Most notifications one source holds at once, so no one program can fill
/// the area and crowd every other out.
pub const SOURCE_NOTIFICATIONS_MAX: usize = 8;

/// How long a notification has to be noticed before it leaves.
const NOTICED_NS: u64 = 4 * NANOS_PER_SEC_U64;

/// And to be read, for each character it shows: an unhurried reader's pace.
const READ_NS: u64 = 60 * NANOS_PER_MILLI;

/// How long `note` is read before it leaves, or none where it stays until it
/// is dismissed.
fn reading_time(note: &TransientNotification) -> Option<u64> {
    if note.severity == NotifySeverity::Critical {
        return None;
    }
    let characters = note.title.chars().count() + note.body.chars().count();
    let characters = u64::try_from(characters).unwrap_or(u64::MAX);
    Some(NOTICED_NS.saturating_add(READ_NS.saturating_mul(characters)))
}

/// Who raised a notification, as the kernel attested it at the raise.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Producer {
    /// The process instance, which alone may update or clear the notice: a
    /// recycled pid names a different instance.
    pub instance: ProcId,
    /// The pid the instance called as, by which a reaped child's notices are
    /// dropped.
    pub pid: u64,
    /// The signed bundle it runs, which is what the notification policy is
    /// keyed on.
    pub source: BundleId,
}

/// A stable identifier for a status signal, so the session can replace the
/// signal set without a glyph losing its identity.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct IconId(pub u64);

/// The notification-area id the screen-recording indicator goes by.
pub const SCREEN_RECORDING_SIGNAL: IconId = IconId(0x6361_7074_0001);

/// The kind of a persistent status signal, selecting the glyph it draws.
///
/// A closed set: a status signal names *what it is*, so the renderer resolves
/// the one right glyph and a later live feed can attach a reading — never a
/// free-form asset string. Adding a kind is a reviewed one-line change.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum StatusKind {
    /// Network connectivity: some interface is connected.
    Network,
    /// No interface is connected.
    NetworkOffline,
    /// The radio the bar speaks for is joined, its signal this many bars,
    /// 0 to 3.
    Wifi(u8),
    /// The radio is joining a network.
    WifiJoining,
    /// The radio is on and joined to nothing.
    WifiDisconnected,
    /// The radio is off.
    WifiOff,
    /// Audio output volume.
    Volume,
    /// Audio output, muted.
    Muted,
    /// Sound being recorded.
    Recording,
    /// Battery charge.
    Battery,
    /// The screen being recorded by the desktop; a press stops it.
    ScreenRecording,
}

impl StatusKind {
    /// The shared `lib/icon` glyph this kind draws.
    #[must_use]
    pub const fn icon(self) -> IconKind {
        match self {
            Self::Network => IconKind::Network,
            Self::NetworkOffline => IconKind::NetworkOffline,
            Self::Wifi(bars) => IconKind::wifi_signal(bars),
            Self::WifiJoining => IconKind::WifiJoining,
            Self::WifiDisconnected => IconKind::WifiDisconnected,
            Self::WifiOff => IconKind::WifiOff,
            Self::Volume => IconKind::Volume,
            Self::Muted => IconKind::VolumeMuted,
            Self::Recording => IconKind::Microphone,
            Self::Battery => IconKind::Battery,
            Self::ScreenRecording => IconKind::StopRecording,
        }
    }
}

/// One persistent status signal in the notification area.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusSignal {
    /// The signal's stable id.
    pub id: IconId,
    /// What the signal reports (selects its glyph).
    pub kind: StatusKind,
}

impl StatusSignal {
    /// A status signal of `kind` identified by `id`.
    #[must_use]
    pub const fn new(id: IconId, kind: StatusKind) -> Self {
        Self { id, kind }
    }
}

/// A transient notification raised by a producer service.
///
/// Within its producer's instance the `key` names one notification, so a
/// later raise with the same `(producer, key)` updates it in place and a clear
/// removes exactly it. The `title`/`body` are producer-supplied display text
/// (already validated by the notification IPC decoder); they carry no
/// authority.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransientNotification {
    /// Who raised it.
    pub producer: Producer,
    /// The producer-chosen slot naming this notification within `producer`.
    pub key: u32,
    /// How prominently the notification is presented.
    pub severity: NotifySeverity,
    /// The one-line heading.
    pub title: String,
    /// The short body (may be empty for a title-only notification).
    pub body: String,
}

impl TransientNotification {
    /// A notification from its attested producer, key, severity, and text.
    #[must_use]
    pub fn new(
        producer: Producer,
        key: u32,
        severity: NotifySeverity,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            producer,
            key,
            severity,
            title: title.into(),
            body: body.into(),
        }
    }
}

/// The presentation rank of a severity: higher sorts ahead. `NotifySeverity`
/// is a wire enum with no ordering of its own, so the *display* precedence
/// lives here, beside the model that presents it.
const fn severity_rank(severity: NotifySeverity) -> u8 {
    match severity {
        NotifySeverity::Info => 0,
        NotifySeverity::Success => 1,
        NotifySeverity::Warning => 2,
        NotifySeverity::Critical => 3,
    }
}

/// One stored notification: the recency sequence that orders it within its
/// severity, how much longer it is read, and how much of its place in the
/// popover it takes.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Stored {
    seq: u64,
    note: TransientNotification,
    /// The reading left before it leaves, or none where it stays until it is
    /// dismissed.
    left_ns: Option<u64>,
    /// When its reading was last counted, while it is being read.
    read_since: Option<u64>,
    /// Growing into its place as it arrives, and giving it up as it leaves.
    presence: Fade,
    leaving: bool,
}

impl Stored {
    fn new(seq: u64, note: TransientNotification, presence: Fade) -> Self {
        let mut stored = Self {
            seq,
            note,
            left_ns: None,
            read_since: None,
            presence,
            leaving: false,
        };
        stored.read_afresh();
        stored
    }

    /// It is read from the start, whatever it had left.
    fn read_afresh(&mut self) {
        self.left_ns = reading_time(&self.note);
        self.read_since = None;
        self.leaving = false;
    }

    /// Its reading counted up to `now_ns`, and from then on where it is
    /// `read`; it leaves once none is left.
    fn count(&mut self, now_ns: u64, read: bool) {
        self.left_ns = self.reading_left(now_ns);
        self.read_since = read.then_some(now_ns);
        self.leaving |= self.left_ns == Some(0);
    }

    fn reading_left(&self, now_ns: u64) -> Option<u64> {
        let read = self
            .read_since
            .map_or(0, |since| now_ns.saturating_sub(since));
        self.left_ns.map(|left| left.saturating_sub(read))
    }

    /// When its reading runs out, in nanoseconds from `now_ns`, while it is
    /// being read.
    fn leaves_in(&self, now_ns: u64) -> Option<u64> {
        self.read_since?;
        self.reading_left(now_ns).filter(|_| !self.leaving)
    }

    /// Its presence moved on to `now_ns`, set off towards `target` over
    /// `duration_ms` where it was not bound there already, answering whether
    /// the frame draws it otherwise than the last did.
    fn pass(&mut self, now_ns: u64, duration_ms: u16, target: Option<u8>) -> bool {
        let turned = target.filter(|&target| target != self.presence.target());
        if let Some(target) = turned {
            let from = self.presence.strength(now_ns);
            self.presence = Fade::start(now_ns, duration_ms, from, target);
        }
        let moved = self.presence.running();
        if self.presence.finished(now_ns) {
            self.presence.settle();
        }
        turned.is_some() || moved
    }

    /// Whether it has left, its place given up.
    const fn gone(&self) -> bool {
        self.leaving && self.presence.target() == 0 && !self.presence.running()
    }
}

/// The popover the notifications are read in: where it stands, and whether
/// anyone can be reading it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Popover {
    surfacing: Surfacing,
    /// Open, or on its way there.
    up: bool,
    /// The instant the current frame is drawn at.
    at_ns: u64,
    /// Where the last step had it laid out.
    panel: Rect,
    /// The desktop is on screen.
    seen: bool,
    /// Where the pointer rests, while it rests on one of the bar's surfaces.
    pointer: Option<Point>,
    /// Something it follows moved since the last step.
    stirred: bool,
}

impl Popover {
    /// Whether the pointer rests on it, which holds every card.
    fn held(&self) -> bool {
        self.pointer.is_some_and(|at| self.panel.contains(at))
    }
}

impl Default for Popover {
    fn default() -> Self {
        Self {
            surfacing: Surfacing::RESTING,
            up: false,
            at_ns: 0,
            panel: Rect::EMPTY,
            seen: true,
            pointer: None,
            stirred: false,
        }
    }
}

/// What a step of the popover's motion changed.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct NoticeStep {
    /// The popover's place or strength.
    pub(crate) placement: bool,
    /// What it shows.
    pub(crate) cards: bool,
}

/// The notification area's model: the persistent status signals and the
/// transient notifications, each fed by the session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NotificationArea {
    signals: Vec<StatusSignal>,
    notifications: Vec<Stored>,
    next_seq: u64,
    popover: Popover,
}

impl NotificationArea {
    /// An empty notification area.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // --- Status signals ------------------------------------------------

    /// The status signals in display order (leading to trailing).
    #[must_use]
    pub fn signals(&self) -> &[StatusSignal] {
        &self.signals
    }

    /// The number of status signals — the count the bar lays icon slots for.
    #[must_use]
    pub fn signal_count(&self) -> usize {
        self.signals.len()
    }

    /// Replace the status signals, dropping any later duplicate id (fail
    /// closed: a repeated id keeps its first, deterministic slot rather than
    /// drawing the same signal twice), and hand back the ones they replace.
    pub fn set_signals(&mut self, signals: Vec<StatusSignal>) -> Vec<StatusSignal> {
        let mut deduped: Vec<StatusSignal> = Vec::with_capacity(signals.len());
        for signal in signals {
            if deduped.iter().any(|kept| kept.id == signal.id) {
                continue;
            }
            deduped.push(signal);
        }
        core::mem::replace(&mut self.signals, deduped)
    }

    // --- Transient notifications --------------------------------------

    /// The transient notifications in display order: highest severity first,
    /// then most recently raised.
    pub fn notifications(&self) -> impl Iterator<Item = &TransientNotification> + '_ {
        self.notifications.iter().map(|stored| &stored.note)
    }

    /// The transient notification at display `index`, if any.
    #[must_use]
    pub fn notification(&self, index: usize) -> Option<&TransientNotification> {
        self.notifications.get(index).map(|stored| &stored.note)
    }

    /// The number of transient notifications currently raised.
    #[must_use]
    pub fn notification_count(&self) -> usize {
        self.notifications.len()
    }

    /// Whether any transient notification is raised.
    #[must_use]
    pub fn has_notifications(&self) -> bool {
        !self.notifications.is_empty()
    }

    /// Raise a notification, or update it in place when one with the same
    /// `(producer, key)` is already showing, refreshing its recency and read
    /// from the start again. Answers what it did — re-raising byte-identical
    /// content keeps its place and is [`Raised::Unchanged`], unless it was on
    /// its way out.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] for a new notification past
    /// [`NOTIFICATIONS_MAX`] or its source's [`SOURCE_NOTIFICATIONS_MAX`];
    /// nothing changes. An update in place is never refused.
    pub fn raise(&mut self, note: TransientNotification) -> Result<Raised, Errno> {
        if let Some(pos) = self.position(note.producer.instance, note.key) {
            if self.notifications[pos].note == note && !self.notifications[pos].leaving {
                return Ok(Raised::Unchanged);
            }
            let seq = self.alloc_seq();
            let stored = &mut self.notifications[pos];
            stored.note = note;
            stored.seq = seq;
            stored.read_afresh();
            self.popover.stirred = true;
            self.sort();
            return Ok(Raised::Replaced);
        }
        let held = self
            .notifications
            .iter()
            .filter(|stored| stored.note.producer.source == note.producer.source)
            .count();
        if self.notifications.len() >= NOTIFICATIONS_MAX || held >= SOURCE_NOTIFICATIONS_MAX {
            return Err(Errno::LimitExceeded);
        }
        let seq = self.alloc_seq();
        // One raised into an open popover grows into its place; the first
        // arrives with the popover, whole.
        let presence = Fade::at(if self.popover.up { 0 } else { u8::MAX });
        self.notifications.push(Stored::new(seq, note, presence));
        self.popover.stirred = true;
        self.sort();
        Ok(Raised::Shown)
    }

    /// Have the notification identified by `(producer, key)` leave, as its
    /// user asked. Returns whether one was showing that was not leaving
    /// already.
    pub fn dismiss(&mut self, producer: ProcId, key: u32) -> bool {
        let Some(pos) = self.position(producer, key) else {
            return false;
        };
        let stored = &mut self.notifications[pos];
        if stored.leaving {
            return false;
        }
        stored.left_ns = Some(0);
        self.popover.stirred = true;
        true
    }

    /// Clear the notification identified by `(producer, key)`. Returns whether
    /// one was removed (idempotent: clearing an absent notification is a
    /// no-op, not an error).
    pub fn clear(&mut self, producer: ProcId, key: u32) -> bool {
        self.retain(|note| !(note.producer.instance == producer && note.key == key))
    }

    /// Clear every notification raised as `pid` — how the session drops a
    /// reaped child's notifications. Returns whether any were removed.
    ///
    /// By pid rather than instance because a reap names a pid; any notice
    /// under it is from that child or from an earlier holder of the pid, and
    /// both are gone.
    pub fn clear_pid(&mut self, pid: u64) -> bool {
        self.retain(|note| note.producer.pid != pid)
    }

    /// Keep only the notifications `keep` answers `true` for — how the session
    /// withdraws what a changed policy no longer admits. Returns whether any
    /// were removed.
    pub fn retain(&mut self, mut keep: impl FnMut(&TransientNotification) -> bool) -> bool {
        let before = self.notifications.len();
        self.notifications.retain(|stored| keep(&stored.note));
        let changed = self.notifications.len() != before;
        self.popover.stirred |= changed;
        self.close_if_empty();
        changed
    }

    /// The popover of an area with nothing left to show is gone with it.
    fn close_if_empty(&mut self) {
        if self.notifications.is_empty() {
            self.popover = Popover {
                seen: self.popover.seen,
                pointer: self.popover.pointer,
                ..Popover::default()
            };
        }
    }

    // --- The popover ---------------------------------------------------

    /// Whether the desktop is on screen: nobody reads a notification while it
    /// is not.
    pub(crate) fn set_seen(&mut self, seen: bool) {
        self.popover.stirred |= seen != self.popover.seen && self.has_notifications();
        self.popover.seen = seen;
    }

    /// The pointer rests at `point`, or on none of the bar's surfaces.
    pub(crate) fn set_pointer(&mut self, point: Option<Point>) {
        let held = self.popover.held();
        self.popover.pointer = point;
        self.popover.stirred |= held != self.popover.held();
    }

    /// Whether the popover is on its way out with the last of what it showed:
    /// nothing on it acts any more.
    #[must_use]
    pub const fn is_departing(&self) -> bool {
        !self.popover.up && self.popover.surfacing.departing()
    }

    /// How far toward the bar the popover stands, and how strongly it is
    /// drawn, in the current frame: unseen until the step that has it rise.
    #[must_use]
    pub fn placement(&self) -> (i32, u8) {
        if self.popover.up || self.popover.surfacing.departing() {
            self.popover.surfacing.placement(self.popover.at_ns)
        } else {
            (0, 0)
        }
    }

    /// How much of its place the notification at display `index` takes in the
    /// current frame.
    pub(crate) fn presence(&self, index: usize) -> u8 {
        self.notifications
            .get(index)
            .map_or(0, |stored| stored.presence.strength(self.popover.at_ns))
    }

    /// Whether a step at `now_ns` would change anything.
    pub(crate) fn step_due(&self, now_ns: u64) -> bool {
        self.popover.stirred
            || self.popover.surfacing.moving()
            || self
                .notifications
                .iter()
                .any(|stored| stored.presence.running() || stored.leaves_in(now_ns) == Some(0))
    }

    /// Step to `now_ns`, `layout` being the popover as it last stood: the
    /// cards read are counted, the popover opens for a notification that
    /// stays and closes with the last that leaves, each card moves on into
    /// its place or out of it, and those gone are forgotten.
    pub(crate) fn step(
        &mut self,
        now_ns: u64,
        layout: &NotificationsLayout,
        motion: MotionTheme,
        scale: Scale,
    ) -> NoticeStep {
        let popover = &mut self.popover;
        popover.at_ns = now_ns;
        popover.panel = layout.panel;
        let read = popover.seen && !popover.held();
        let shown = layout.cards.len();
        for (index, stored) in self.notifications.iter_mut().enumerate() {
            stored.count(now_ns, read && index < shown);
            if stored.leaving && index >= shown {
                stored.presence = Fade::at(0);
            }
        }
        let stays = self.notifications.iter().any(|stored| !stored.leaving);
        let span = motion.duration(MotionInteraction::NoticePass);
        if stays && !popover.up {
            let span = motion.duration(MotionInteraction::PanelOpen);
            popover.surfacing.open(now_ns, span, scale);
        } else if !stays && popover.up {
            popover.surfacing.close(now_ns, span, scale);
        }
        let turned = popover.up != stays;
        popover.up = stays;
        let placement = popover.surfacing.advance(now_ns) || turned;
        let mut cards = false;
        for stored in self.notifications.iter_mut().take(shown) {
            // With nothing staying, the cards leave with the popover.
            let target = stays.then_some(if stored.leaving { 0 } else { u8::MAX });
            cards |= stored.pass(now_ns, span, target);
        }
        let departed = !stays && !popover.surfacing.departing();
        let before = self.notifications.len();
        self.notifications
            .retain(|stored| !departed && !stored.gone());
        // What is left lies elsewhere, which may have left the pointer off
        // it and let another card into view.
        self.popover.stirred = self.notifications.len() != before;
        cards |= self.popover.stirred;
        self.close_if_empty();
        NoticeStep { placement, cards }
    }

    /// Nanoseconds until the next step is due on a display refreshing at
    /// `refresh`, or `None` while nothing moves and nothing is being read.
    #[must_use]
    pub fn next_step_in(&self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        if self.popover.stirred {
            return Some(0);
        }
        let popover = self.popover.surfacing.next_frame_in(now_ns, refresh);
        self.notifications
            .iter()
            .flat_map(|stored| {
                [
                    stored.presence.next_frame_in(now_ns, refresh),
                    stored.leaves_in(now_ns),
                ]
            })
            .chain([popover])
            .flatten()
            .min()
    }

    fn position(&self, producer: ProcId, key: u32) -> Option<usize> {
        self.notifications
            .iter()
            .position(|stored| stored.note.producer.instance == producer && stored.note.key == key)
    }

    /// Allocate the next recency sequence (saturating; never wraps).
    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    /// Re-sort the notifications into display order: highest severity first,
    /// then most recently raised within a severity.
    fn sort(&mut self) {
        self.notifications.sort_by(|a, b| {
            severity_rank(b.note.severity)
                .cmp(&severity_rank(a.note.severity))
                .then_with(|| b.seq.cmp(&a.seq))
        });
    }
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
