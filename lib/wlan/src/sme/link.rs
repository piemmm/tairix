//! The joined link: the radio, the signal, and roaming.

use tairix_abi::driver::wlan_channel::WlanChannelRequest;
use tairix_abi::wlan::{signal_at_quality, JoinFailure, JoinOutcome, SIGNAL_BAR_EDGES};
use tairix_abi::Errno;

use crate::select::{roam_target, Strength, ROAM_HIGH_DBM, ROAM_LOW_DBM};
use crate::status::REASON_DEAUTH_LEAVING;

use super::{
    After, Ctx, Phase, Purpose, ScanKind, Station, StationEvent, HYSTERESIS_DB, ROAM_SCAN_MAX_NS,
    ROAM_SCAN_MIN_NS, SCAN_INTERVAL_MIN_NS, SIGNAL_POLL_NS,
};

/// The signal thresholds either side of `signal_dbm`: the edges where a
/// signal indicator changes and where roaming starts and stops.
pub(super) fn thresholds_around(signal_dbm: i8) -> (i8, i8) {
    let edges = [
        signal_at_quality(SIGNAL_BAR_EDGES[0]),
        signal_at_quality(SIGNAL_BAR_EDGES[1]),
        ROAM_LOW_DBM,
        ROAM_HIGH_DBM,
        signal_at_quality(SIGNAL_BAR_EDGES[2]),
    ];
    let low = edges
        .into_iter()
        .filter(|edge| *edge < signal_dbm.saturating_sub(HYSTERESIS_DB))
        .max()
        .unwrap_or(i8::MIN);
    let high = edges
        .into_iter()
        .filter(|edge| *edge > signal_dbm.saturating_add(HYSTERESIS_DB))
        .min()
        .unwrap_or(0);
    (low, high.max(low.saturating_add(1)))
}

impl Station {
    /// The link ended without the service asking.
    pub(super) fn lose_link(&mut self, now_ns: u64, reason: u16, by_peer: bool) {
        let Phase::Connected(link) = core::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        self.link_ended(&link, reason, by_peer, false);
        self.outcome = JoinOutcome::Failed;
        self.failure = JoinFailure::Lost;
        self.failure_code = reason;
        self.bsses_at_ns = None;
        self.scan_interval_ns = SCAN_INTERVAL_MIN_NS;
        self.settle(now_ns);
    }

    pub(super) fn left(&mut self, ctx: &mut Ctx<'_>) {
        match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Leaving(After::Join(attempt)) => self.locate_or_join(ctx, attempt),
            Phase::Leaving(After::Idle) => self.settle(ctx.now_ns),
            other => self.phase = other,
        }
    }

    pub(super) fn radio_reply(&mut self, ctx: &mut Ctx<'_>, on: bool, status: Result<(), Errno>) {
        if on != self.radio || matches!(self.phase, Phase::Faulted) {
            return;
        }
        match status {
            Ok(()) if on && matches!(self.phase, Phase::Off) => self.radio_up(ctx),
            Ok(()) => {}
            Err(errno) => {
                self.radio_lost(true);
                self.phase = Phase::Faulted;
                self.calls.clear();
                self.events.push_back(StationEvent::SettingRefused {
                    purpose: Purpose::Radio { on },
                    errno,
                });
            }
        }
    }

    pub(super) fn radio_up(&mut self, ctx: &mut Ctx<'_>) {
        self.radio = true;
        self.autojoin_paused = false;
        self.scan_interval_ns = SCAN_INTERVAL_MIN_NS;
        self.start_idle_scan(ctx, ScanKind::Periodic);
    }

    pub(super) fn radio_changed(&mut self, ctx: &mut Ctx<'_>, on: bool) {
        if matches!(self.phase, Phase::Faulted) || on == self.radio {
            return;
        }
        if on {
            self.radio_up(ctx);
        } else {
            self.radio_lost(false);
        }
    }

    pub(super) fn device_fault(&mut self, code: u16) {
        if let Some(attempt) = self.take_attempt() {
            self.record_failure(&attempt, JoinFailure::DeviceFault, code);
        }
        self.radio_lost(false);
        self.phase = Phase::Faulted;
        self.calls.clear();
        self.events.push_back(StationEvent::DeviceFault { code });
    }

    pub(super) fn signal_event(&mut self, now_ns: u64, signal_dbm: i8) {
        let Phase::Connected(link) = &mut self.phase else {
            return;
        };
        link.signal_dbm = signal_dbm;
        // Neither request carries a field to bound.
        let _ = self.queue(&WlanChannelRequest::Signal, Purpose::Signal);
        self.signal_moved(now_ns, signal_dbm);
        self.changed();
    }

    /// Re-arm what follows the signal: the thresholds around it, and the
    /// roaming scans while it is weak.
    pub(super) fn signal_moved(&mut self, now_ns: u64, signal_dbm: i8) {
        let thresholds = self.thresholds;
        let Phase::Connected(link) = &mut self.phase else {
            return;
        };
        let mut arm = None;
        if thresholds {
            let wanted = thresholds_around(signal_dbm);
            if link.armed != Some(wanted) {
                link.armed = Some(wanted);
                arm = Some(wanted);
            }
        } else if link.signal_poll_ns.is_none() {
            link.signal_poll_ns = Some(now_ns.saturating_add(SIGNAL_POLL_NS));
        }
        if signal_dbm < ROAM_LOW_DBM {
            if link.roam_next_ns.is_none() && link.scan.is_none() {
                link.roam_next_ns = Some(now_ns);
            }
        } else if signal_dbm > ROAM_HIGH_DBM {
            link.roam_next_ns = None;
            link.roam_interval_ns = ROAM_SCAN_MIN_NS;
        }
        if let Some((low_dbm, high_dbm)) = arm {
            // thresholds_around answers low below high.
            let _ = self.queue(
                &WlanChannelRequest::Thresholds { low_dbm, high_dbm },
                Purpose::Thresholds,
            );
        }
    }

    pub(super) fn schedule_roam(&mut self, now_ns: u64) {
        let Phase::Connected(link) = &mut self.phase else {
            return;
        };
        if link.signal_dbm < ROAM_LOW_DBM {
            link.roam_next_ns = Some(now_ns.saturating_add(link.roam_interval_ns));
            link.roam_interval_ns = link
                .roam_interval_ns
                .saturating_mul(2)
                .min(ROAM_SCAN_MAX_NS);
        } else {
            link.roam_next_ns = None;
        }
    }

    pub(super) fn link_timers(&mut self, ctx: &mut Ctx<'_>) {
        let now = ctx.now_ns;
        let Phase::Connected(link) = &mut self.phase else {
            return;
        };
        let poll = link.signal_poll_ns.is_some_and(|at| at <= now);
        if poll {
            link.signal_poll_ns = Some(now.saturating_add(SIGNAL_POLL_NS));
        }
        let roam = link.scan.is_none() && link.roam_next_ns.is_some_and(|at| at <= now);
        if roam {
            link.roam_next_ns = None;
        }
        if poll {
            // Neither request carries a field to bound.
            let _ = self.queue(&WlanChannelRequest::Signal, Purpose::Signal);
        }
        if roam {
            self.start_link_scan(ctx, ScanKind::Roam);
        }
    }

    /// A scan made while joined finished: roam if a better BSS of the network
    /// turned up while the signal is weak.
    pub(super) fn roam_scanned(&mut self, ctx: &mut Ctx<'_>, kind: ScanKind) {
        let now = ctx.now_ns;
        let Phase::Connected(link) = &mut self.phase else {
            return;
        };
        link.scan = None;
        if kind == ScanKind::Requested && link.signal_dbm >= ROAM_LOW_DBM {
            return;
        }
        let (network, bssid) = (link.network, link.bss.bssid);
        let current = (link.signal_dbm, link.bss.channel.band());
        let strength = Strength::of(link.negotiated.as_ref());
        let target = ctx.profile(&network).and_then(|profile| {
            roam_target(
                &self.bsses,
                profile,
                &self.radio_caps,
                (&bssid, current.0, current.1),
                strength,
                self.usable(now),
            )
            .map(|choice| (choice.bss.clone(), choice.negotiated))
        });
        let Some((bss, negotiated)) = target else {
            self.schedule_roam(now);
            return;
        };
        let Phase::Connected(link) = core::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let hidden = ctx.profile(&network).is_some_and(|profile| profile.hidden);
        self.link_ended(&link, REASON_DEAUTH_LEAVING, false, true);
        let attempt = self.new_attempt(now, network, hidden, true);
        self.join_target(ctx, attempt, bss, negotiated);
    }
}
