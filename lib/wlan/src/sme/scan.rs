//! Scanning: starting a scan, paging its results in, and what each scan was for.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::driver::net::MAC_ADDRESS_LEN;
use tairix_abi::driver::wlan_channel::{
    BssRecord, DeviceFeatures, ResultsPage, ScanRequest, ScanStatus, WlanChannelRequest,
    BSS_TABLE_MAX, RESULTS_LIMIT_MAX,
};
use tairix_abi::wlan::{JoinFailure, Ssid};

use crate::bss::Bss;
use crate::MacAddress;

use super::{
    Ctx, Paging, Phase, Purpose, ScanJob, ScanKind, Stage, Station, RESULT_PAGES_MAX,
    SCAN_DEADLINE_NS, SCAN_INTERVAL_MAX_NS,
};

/// Fold a results record into `found`, the latest record of a BSS winning;
/// a record whose elements do not read is left out.
pub(super) fn take_record(found: &mut BTreeMap<MacAddress, Bss>, record: &BssRecord<'_>) {
    let Ok(bss) = Bss::from_record(record) else {
        return;
    };
    if let Some(held) = found.get_mut(&bss.bssid) {
        *held = bss;
    } else if found.len() < BSS_TABLE_MAX {
        found.insert(bss.bssid, bss);
    }
}

impl Station {
    pub(super) fn start_idle_scan(&mut self, ctx: &mut Ctx<'_>, kind: ScanKind) {
        if let Some(job) = self.start_scan(ctx, kind, None, true) {
            self.phase = Phase::Scanning(job);
        } else {
            self.phase = Phase::Idle;
            self.scan_backoff(ctx.now_ns);
        }
        self.changed();
    }

    pub(super) fn start_link_scan(&mut self, ctx: &mut Ctx<'_>, kind: ScanKind) {
        let job = self.start_scan(ctx, kind, None, false);
        match (&mut self.phase, job) {
            (Phase::Connected(link), Some(job)) => link.scan = Some(job),
            (Phase::Connected(_), None) => self.schedule_roam(ctx.now_ns),
            _ => {}
        }
    }

    /// Start a scan of `kind`, probing for `probe` or, with none, for the
    /// hidden networks it may find. Unjoined, each scan goes from a fresh
    /// random address, and a radio that cannot set one listens rather than
    /// announce itself, unless a hidden network must be asked for by name.
    /// Joined, only the joined network's own name is probed: the rest of
    /// what is remembered stays unsaid.
    pub(super) fn start_scan(
        &mut self,
        ctx: &mut Ctx<'_>,
        kind: ScanKind,
        probe: Option<Ssid>,
        disconnected: bool,
    ) -> Option<ScanJob> {
        self.scans_started = self.scans_started.wrapping_add(1);
        let id = self.scans_started;
        let slots = usize::from(self.info.max_scan_ssids);
        let mut ssids: Vec<Ssid> = Vec::with_capacity(slots);
        if let Some(ssid) = probe {
            ssids.extend((slots > 0).then_some(ssid));
        } else if !disconnected {
            let joined = self
                .network()
                .filter(|network| ctx.profile(network).is_some_and(|profile| profile.hidden));
            ssids.extend(joined.filter(|_| slots > 0).map(|network| network.ssid));
        } else {
            let hidden: Vec<Ssid> = ctx
                .known
                .iter()
                .filter(|profile| profile.hidden && profile.autojoin)
                .map(|profile| profile.network().ssid)
                .collect();
            if !hidden.is_empty() {
                let take = hidden.len().min(slots);
                ssids.extend((0..take).map(|at| hidden[(self.hidden_cursor + at) % hidden.len()]));
                self.hidden_cursor = (self.hidden_cursor + take) % hidden.len();
            }
        }
        let randomizes = self.info.features.contains(DeviceFeatures::SCAN_ADDRESS);
        let address = (disconnected && randomizes).then(|| {
            let mut octets = [0u8; MAC_ADDRESS_LEN];
            ctx.rng.fill(&mut octets);
            MacAddress::local_unicast(octets)
        });
        let active = !disconnected || randomizes || !ssids.is_empty();
        let request = ScanRequest::new(id, active, address, &ssids, &[]).ok()?;
        self.queue(&WlanChannelRequest::Scan(request), Purpose::Scan { id })
            .ok()?;
        Some(ScanJob {
            id,
            kind,
            deadline_ns: ctx.now_ns.saturating_add(SCAN_DEADLINE_NS),
            paging: None,
        })
    }

    pub(super) fn scan_job(&mut self, id: u32) -> Option<&mut ScanJob> {
        match &mut self.phase {
            Phase::Scanning(job) => Some(job),
            Phase::Joining(attempt) => match &mut attempt.stage {
                Stage::Locate(job) => Some(job),
                _ => None,
            },
            Phase::Connected(link) => link.scan.as_mut(),
            _ => None,
        }
        .filter(|job| job.id == id)
    }

    pub(super) fn scan_done(&mut self, ctx: &mut Ctx<'_>, id: u32, status: ScanStatus) {
        let Some(job) = self.scan_job(id) else { return };
        if job.paging.is_some() {
            return;
        }
        if status == ScanStatus::Failed {
            self.scan_aborted(ctx.now_ns, id);
            return;
        }
        job.paging = Some(Paging {
            pages: 0,
            found: BTreeMap::new(),
        });
        self.request_page(ctx, id, 0);
    }

    pub(super) fn request_page(&mut self, ctx: &mut Ctx<'_>, id: u32, offset: u16) {
        let request = WlanChannelRequest::Results {
            offset,
            limit: RESULTS_LIMIT_MAX,
        };
        if self
            .queue(&request, Purpose::Results { id, offset })
            .is_err()
        {
            self.scan_complete(ctx, id);
        }
    }

    pub(super) fn results(&mut self, ctx: &mut Ctx<'_>, id: u32, offset: u16, reply: &[u8]) {
        let Some(job) = self.scan_job(id) else { return };
        let Some(paging) = job.paging.as_mut() else {
            return;
        };
        paging.pages += 1;
        let mut next = None;
        if let Ok(page) = ResultsPage::decode(reply) {
            let count = page.records();
            let total = page.total;
            for record in page {
                take_record(&mut paging.found, &record);
            }
            let after = offset.saturating_add(count);
            if count > 0
                && after < total
                && paging.pages < RESULT_PAGES_MAX
                && paging.found.len() < BSS_TABLE_MAX
            {
                next = Some(after);
            }
        }
        match next {
            Some(offset) => self.request_page(ctx, id, offset),
            None => self.scan_complete(ctx, id),
        }
    }

    pub(super) fn scan_complete(&mut self, ctx: &mut Ctx<'_>, id: u32) {
        let Some(job) = self.scan_job(id) else { return };
        let kind = job.kind;
        self.bsses = job
            .paging
            .take()
            .map(|paging| paging.found.into_values().collect())
            .unwrap_or_default();
        self.bsses_at_ns = Some(ctx.now_ns);
        self.networks_changed();
        self.changed();
        match (&self.phase, kind) {
            (Phase::Scanning(_), _) => self.settle(ctx.now_ns),
            (Phase::Joining(_), _) => self.located(ctx),
            (Phase::Connected(_), _) => self.roam_scanned(ctx, kind),
            _ => {}
        }
    }

    /// A scan could not run or its results not be read.
    pub(super) fn scan_aborted(&mut self, now_ns: u64, id: u32) {
        if self.scan_job(id).is_none() {
            return;
        }
        self.changed();
        match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Joining(attempt) => self.fail(now_ns, &attempt, JoinFailure::DeviceFault, 0),
            Phase::Connected(mut link) => {
                link.scan = None;
                self.phase = Phase::Connected(link);
                self.schedule_roam(now_ns);
            }
            _ => self.scan_backoff(now_ns),
        }
    }

    /// Wait the scan interval for the next periodic scan, doubling it.
    pub(super) fn scan_backoff(&mut self, now_ns: u64) {
        self.changed();
        if self.autojoin_paused {
            return;
        }
        self.next_scan_ns = Some(now_ns.saturating_add(self.scan_interval_ns));
        self.scan_interval_ns = self
            .scan_interval_ns
            .saturating_mul(2)
            .min(SCAN_INTERVAL_MAX_NS);
    }
}
