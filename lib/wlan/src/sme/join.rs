//! Joining: the target BSS, SAE, association, the 4-way handshake and the
//! port, and how each way a join ends is told.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::driver::net::AttachedTo;
use tairix_abi::driver::wlan_channel::{
    DeviceFeatures, JoinAuth, JoinParams, JoinStage, Mfp, WlanChannelRequest,
};
use tairix_abi::wlan::{Akm, JoinFailure, JoinOutcome, NetworkKey, PMKID_LEN};
use tairix_abi::Errno;
use tairix_crypto::ieee80211::PMK_LEN;

use crate::bss::Bss;
use crate::ie;
use crate::keys::Pmk;
use crate::profile::Profile;
use crate::rsn::{build_rsne, build_rsnxe, Negotiated, Rsne, SaePwe};
use crate::sae::{Credential, Initiator, SaeFailure, Step as SaeStep, RETRANSMIT_NS};
use crate::status::{
    CHALLENGE_FAIL, FINITE_CYCLIC_GROUP_NOT_SUPPORTED, INVALID_PMKID, REASON_4WAY_TIMEOUT,
    REASON_DEAUTH_LEAVING, REASON_IE_IN_4WAY_DIFFERS, REASON_UNSPECIFIED, UNSPECIFIED_FAILURE,
};
use crate::supplicant::{HandshakeConfig, HandshakeError, Step as KeyStep, Supplicant};
use crate::MacAddress;

use super::{
    Attempt, Ctx, Link, Phase, Purpose, ScanKind, Stage, Station, StationEvent, Target,
    HANDSHAKE_DEADLINE_NS, JOIN_DEADLINE_NS, OFFLOAD_DEADLINE_NS, ROAM_SCAN_MIN_NS,
    SAE_DEADLINE_NS, SCAN_INTERVAL_MIN_NS,
};

/// What a handshake frame from the AP leads to.
enum KeyOutcome {
    Step(NetworkKey, KeyStep),
    Unsafe,
    Broken,
    Discard,
}

fn held_pmk(pmk: &[u8; PMK_LEN]) -> Pmk {
    let mut held = Pmk::new();
    held.copy_from_slice(pmk);
    held
}

/// What an SAE failure tells the person joining.
pub(super) fn sae_failure(failure: SaeFailure, confirmed: bool) -> (JoinFailure, u16) {
    match failure {
        SaeFailure::Confirm => (JoinFailure::WrongPassphrase, 0),
        SaeFailure::Retries if confirmed => (JoinFailure::WrongPassphrase, 0),
        SaeFailure::Retries => (JoinFailure::NoAnswer, 0),
        SaeFailure::Refused(code @ (CHALLENGE_FAIL | UNSPECIFIED_FAILURE)) if confirmed => {
            (JoinFailure::WrongPassphrase, code)
        }
        SaeFailure::Refused(code) => (JoinFailure::Refused, code),
        SaeFailure::UnsupportedGroup => {
            (JoinFailure::Unsupported, FINITE_CYCLIC_GROUP_NOT_SUPPORTED)
        }
        SaeFailure::Malformed | SaeFailure::Crypto => (JoinFailure::SecurityCheck, 0),
    }
}

/// Sort a supplicant's answer into what the engine does with it.
fn key_outcome(network: NetworkKey, result: Result<KeyStep, HandshakeError>) -> KeyOutcome {
    match result {
        Ok(step) => KeyOutcome::Step(network, step),
        Err(HandshakeError::Downgrade) => KeyOutcome::Unsafe,
        Err(HandshakeError::MissingKey | HandshakeError::Unwrap | HandshakeError::Derivation) => {
            KeyOutcome::Broken
        }
        // An unauthenticated frame proves nothing about the AP: drop it.
        Err(
            HandshakeError::Malformed(_)
            | HandshakeError::Unexpected
            | HandshakeError::Replayed
            | HandshakeError::Mic
            | HandshakeError::Nonce,
        ) => KeyOutcome::Discard,
    }
}

impl Target {
    /// The RSN element the join asked for and the one `request` carried,
    /// where they differ.
    fn rewritten<'a>(&'a self, request: &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
        let sent = ie::first(request, ie::id::RSN)?.raw;
        let asked = ie::first(&self.ies, ie::id::RSN).map_or(&[][..], |rsne| rsne.raw);
        (asked != sent).then_some((asked, sent))
    }

    /// Go by the association request the radio sent, as the AP does: message
    /// 2 repeats its security elements, and management frames are protected
    /// only where it offers to. A radio that does not say sent what it was
    /// asked to. [`None`] where `request` is for other security than `asked`.
    fn go_by(&mut self, asked: Negotiated, request: &[u8]) -> Option<Negotiated> {
        let Some(rsne) = ie::first(request, ie::id::RSN) else {
            return Some(asked);
        };
        let agreed = asked.as_sent(&Rsne::parse(rsne.body).ok()?)?;
        self.negotiated = Some(agreed);
        self.ies.clear();
        self.ies.extend_from_slice(rsne.raw);
        if let Some(extension) = ie::first(request, ie::id::RSNX) {
            self.ies.extend_from_slice(extension.raw);
        }
        Some(agreed)
    }
}

impl Station {
    pub(super) fn located(&mut self, ctx: &mut Ctx<'_>) {
        let Phase::Joining(attempt) = core::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        if let Some((bss, negotiated)) = self.best_of(ctx, &attempt.network) {
            self.join_target(ctx, attempt, bss, negotiated);
        } else {
            let heard = self
                .bsses
                .iter()
                .any(|bss| bss.ssid == attempt.network.ssid);
            let failure = if heard {
                JoinFailure::Unsupported
            } else {
                JoinFailure::NotFound
            };
            self.fail(ctx.now_ns, &attempt, failure, 0);
        }
    }

    /// Send the join to `bss`.
    pub(super) fn join_target(
        &mut self,
        ctx: &mut Ctx<'_>,
        mut attempt: Box<Attempt>,
        bss: Bss,
        negotiated: Option<Negotiated>,
    ) {
        let now = ctx.now_ns;
        let Some(profile) = ctx.profile(&attempt.network) else {
            self.fail(now, &attempt, JoinFailure::Unsupported, 0);
            return;
        };
        let features = self.info.features;
        let private = features.contains(DeviceFeatures::SET_ADDRESS) && profile.private;
        let address = if private {
            ctx.known
                .private_address(&self.info.permanent, &attempt.network)
        } else {
            self.info.permanent
        };
        let sae = negotiated.is_some_and(|negotiated| negotiated.akm == Akm::Sae);
        let host_sae = features.contains(DeviceFeatures::SAE_HOST);
        let cached = if sae && host_sae && !attempt.pmksa_refused {
            self.pmksa
                .find(&bss.bssid, &attempt.network, now)
                .map(|(_, pmkid)| *pmkid)
        } else {
            None
        };
        let mut ies = Vec::new();
        if let Some(negotiated) = &negotiated {
            build_rsne(negotiated, cached.as_ref(), &mut ies);
            build_rsnxe(negotiated, &mut ies);
        }
        let (auth, stage, deadline) = match (sae, cached, host_sae, profile.sae_password()) {
            (false, ..) | (true, Some(_), ..) => {
                (JoinAuth::Open, Stage::Associating, JOIN_DEADLINE_NS)
            }
            (true, None, true, _) => (JoinAuth::SaeHost, Stage::SaeStarting, JOIN_DEADLINE_NS),
            (true, None, false, Some(password)) => (
                JoinAuth::SaeOffload { password },
                Stage::Offload,
                OFFLOAD_DEADLINE_NS,
            ),
            (true, None, false, None) => {
                self.fail(now, &attempt, JoinFailure::Unsupported, 0);
                return;
            }
        };
        let params = JoinParams {
            join: attempt.join,
            bssid: bss.bssid,
            ssid: bss.ssid,
            channel: bss.channel,
            akm: negotiated.map(|negotiated| negotiated.akm),
            pairwise: negotiated.map(|negotiated| negotiated.pairwise),
            group: negotiated.map(|negotiated| negotiated.group),
            group_mgmt: negotiated.and_then(|negotiated| negotiated.group_mgmt),
            mfp: negotiated.map_or(Mfp::Disabled, |negotiated| negotiated.mfp),
            address: private.then_some(address),
            ies: &ies,
            auth,
        };
        let queued = self.queue(
            &WlanChannelRequest::Join(params),
            Purpose::Join { join: attempt.join },
        );
        attempt.target = Some(Target {
            bss,
            negotiated,
            address,
            private,
            ies,
            pmksa: cached.is_some(),
        });
        attempt.early = None;
        if queued.is_err() {
            self.fail(now, &attempt, JoinFailure::DeviceFault, 0);
            return;
        }
        attempt.set_deadline(now.saturating_add(deadline));
        attempt.stage = stage;
        self.phase = Phase::Joining(attempt);
        self.changed();
    }

    /// The attempt in hand, if it is `join` and its join has gone out.
    pub(super) fn attempt_for(&mut self, join: u32) -> Option<&mut Attempt> {
        match &mut self.phase {
            Phase::Joining(attempt) if attempt.join == join && attempt.target.is_some() => {
                Some(attempt)
            }
            _ => None,
        }
    }

    pub(super) fn take_attempt(&mut self) -> Option<Box<Attempt>> {
        match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Joining(attempt) => Some(attempt),
            other => {
                self.phase = other;
                None
            }
        }
    }

    /// End the attempt in hand with `failure`.
    ///
    /// A BSS that failed is passed over a while, so the next choice, made on
    /// the next tick, is never the same, and a network whose credential
    /// failed [`CREDENTIAL_STRIKES`](super::CREDENTIAL_STRIKES) times in a
    /// row is not joined on its own again until the credential changes.
    pub(super) fn fail(&mut self, now_ns: u64, attempt: &Attempt, failure: JoinFailure, code: u16) {
        if failure == JoinFailure::WrongPassphrase {
            self.doubt(attempt.network);
        }
        if !matches!(failure, JoinFailure::Superseded | JoinFailure::NotFound) {
            if let Some(target) = &attempt.target {
                self.avoid_bss(target.bss.bssid, now_ns);
                // A cached PMK that failed may be one the AP no longer holds:
                // the next join runs SAE afresh.
                if target.pmksa {
                    self.pmksa.remove(&target.bss.bssid);
                }
            }
        }
        self.record_failure(attempt, failure, code);
        self.settle(now_ns);
    }

    /// End the attempt in hand with `failure`, leaving the association it
    /// may have made.
    pub(super) fn fail_tidily(&mut self, now_ns: u64, failure: JoinFailure, code: u16) {
        let Some(attempt) = self.take_attempt() else {
            return;
        };
        self.tidy(match failure {
            JoinFailure::SecurityCheck => REASON_IE_IN_4WAY_DIFFERS,
            JoinFailure::WrongPassphrase => REASON_4WAY_TIMEOUT,
            _ => REASON_DEAUTH_LEAVING,
        });
        self.fail(now_ns, &attempt, failure, code);
    }

    pub(super) fn join_refused(&mut self, now_ns: u64, join: u32, errno: Errno) {
        if errno == Errno::Stale {
            return;
        }
        if self.attempt_for(join).is_some() {
            self.fail_tidily(now_ns, JoinFailure::DeviceFault, 0);
        } else if matches!(&self.phase, Phase::Connected(link) if link.join == join) {
            // A key the radio would not take leaves traffic it cannot carry,
            // whoever the AP is: the link ends, the AP not held to blame.
            self.tidy(REASON_UNSPECIFIED);
            self.lose_link(now_ns, REASON_UNSPECIFIED, false);
            self.failure = JoinFailure::DeviceFault;
        }
    }

    pub(super) fn attempt_timed_out(&mut self, now_ns: u64) {
        let Phase::Joining(attempt) = &self.phase else {
            return;
        };
        let psk = attempt.psk();
        match &attempt.stage {
            Stage::Locate(_) => {
                if let Some(attempt) = self.take_attempt() {
                    self.fail(now_ns, &attempt, JoinFailure::DeviceFault, 0);
                }
            }
            Stage::Sae { initiator, .. } => {
                let (failure, code) = sae_failure(SaeFailure::Retries, initiator.confirmed());
                self.abandon_sae(now_ns, failure, code);
            }
            Stage::Handshake(supplicant)
                if psk && supplicant.message_1_answers() >= 2 && !supplicant.completed() =>
            {
                self.fail_tidily(now_ns, JoinFailure::WrongPassphrase, 0);
            }
            Stage::Opening(_) => self.fail_tidily(now_ns, JoinFailure::DeviceFault, 0),
            _ => self.fail_tidily(now_ns, JoinFailure::NoAnswer, 0),
        }
    }

    pub(super) fn auth_start(&mut self, ctx: &mut Ctx<'_>, join: u32, bssid: MacAddress) {
        let now = ctx.now_ns;
        let Some(attempt) = self.attempt_for(join) else {
            return;
        };
        let (Stage::SaeStarting, Some(target)) = (&attempt.stage, &attempt.target) else {
            return;
        };
        if target.bss.bssid != bssid {
            return;
        }
        let (network, address) = (attempt.network, target.address);
        let pwe = target.negotiated.and_then(|negotiated| negotiated.sae_pwe);
        let credential = ctx.profile(&network).and_then(|profile| match pwe {
            Some(SaePwe::HashToElement) => profile.pt().map(|pt| Credential::HashToElement { pt }),
            Some(SaePwe::HuntAndPeck) => profile
                .sae_password()
                .map(|password| Credential::HuntAndPeck { password }),
            None => None,
        });
        let Some(Ok((initiator, body))) =
            credential.map(|credential| Initiator::start(&address, &bssid, credential, ctx.rng))
        else {
            self.abandon_sae(now, JoinFailure::Unsupported, 0);
            return;
        };
        if !self.send_sae(now, join, &body) {
            return;
        }
        if let Some(attempt) = self.attempt_for(join) {
            attempt.stage = Stage::Sae {
                initiator: Box::new(initiator),
                retransmit_ns: now.saturating_add(RETRANSMIT_NS),
            };
            attempt.set_deadline(now.saturating_add(SAE_DEADLINE_NS));
        }
    }

    /// Hand the radio an SAE body; one it will not take ends the attempt.
    pub(super) fn send_sae(&mut self, now_ns: u64, join: u32, body: &[u8]) -> bool {
        let sent = self
            .queue(
                &WlanChannelRequest::AuthTx { join, body },
                Purpose::Join { join },
            )
            .is_ok();
        if !sent {
            self.abandon_sae(now_ns, JoinFailure::DeviceFault, 0);
        }
        sent
    }

    /// Tell the radio the host's SAE failed, and end the attempt.
    pub(super) fn abandon_sae(&mut self, now_ns: u64, failure: JoinFailure, code: u16) {
        let Some(attempt) = self.take_attempt() else {
            return;
        };
        let request = WlanChannelRequest::AuthDone {
            join: attempt.join,
            status: UNSPECIFIED_FAILURE,
            pmkid: [0; PMKID_LEN],
        };
        // A failure carries no PMKID, which is what an AuthDone checks.
        let _ = self.queue(&request, Purpose::Tidy);
        self.fail(now_ns, &attempt, failure, code);
    }

    pub(super) fn auth_rx(&mut self, now_ns: u64, join: u32, body: &[u8]) {
        let Some(attempt) = self.attempt_for(join) else {
            return;
        };
        let network = attempt.network;
        let Some(bssid) = attempt.target.as_ref().map(|target| target.bss.bssid) else {
            return;
        };
        let Stage::Sae {
            initiator,
            retransmit_ns,
        } = &mut attempt.stage
        else {
            return;
        };
        match initiator.on_frame(body) {
            Ok(SaeStep::Send(reply)) => {
                *retransmit_ns = now_ns.saturating_add(RETRANSMIT_NS);
                self.send_sae(now_ns, join, &reply);
            }
            Ok(SaeStep::Accepted(accepted)) => {
                self.pmksa.insert(bssid, network, &accepted, now_ns);
                let request = WlanChannelRequest::AuthDone {
                    join,
                    status: 0,
                    pmkid: accepted.pmkid,
                };
                if self.queue(&request, Purpose::Join { join }).is_err() {
                    self.abandon_sae(now_ns, JoinFailure::DeviceFault, 0);
                    return;
                }
                if let Some(attempt) = self.attempt_for(join) {
                    attempt.stage = Stage::SaeAssociating(Box::new(accepted));
                    attempt.set_deadline(now_ns.saturating_add(JOIN_DEADLINE_NS));
                }
            }
            Ok(SaeStep::Wait) | Err(SaeFailure::Malformed) => {}
            Err(failure) => {
                let (failure, code) = sae_failure(failure, initiator.confirmed());
                self.abandon_sae(now_ns, failure, code);
            }
        }
    }

    pub(super) fn sae_retransmit(&mut self, now_ns: u64) {
        let Phase::Joining(attempt) = &mut self.phase else {
            return;
        };
        let join = attempt.join;
        let Stage::Sae {
            initiator,
            retransmit_ns,
        } = &mut attempt.stage
        else {
            return;
        };
        match initiator.retransmit() {
            Ok(body) => {
                *retransmit_ns = now_ns.saturating_add(RETRANSMIT_NS);
                self.send_sae(now_ns, join, &body);
            }
            Err(failure) => {
                let (failure, code) = sae_failure(failure, initiator.confirmed());
                self.abandon_sae(now_ns, failure, code);
            }
        }
    }

    /// Associated with `bssid`, by a request that carried the elements
    /// `request`.
    pub(super) fn associated(
        &mut self,
        ctx: &mut Ctx<'_>,
        join: u32,
        bssid: MacAddress,
        request: &[u8],
    ) {
        let now = ctx.now_ns;
        let Phase::Joining(attempt) = &mut self.phase else {
            return;
        };
        if attempt.join != join {
            return;
        }
        let Some(target) = &mut attempt.target else {
            return;
        };
        if target.bss.bssid != bssid {
            self.fail_tidily(now, JoinFailure::DeviceFault, 0);
            return;
        }
        let Some(asked) = target.negotiated else {
            if matches!(attempt.stage, Stage::Associating) {
                self.open_port(now, None);
            }
            return;
        };
        let pmk = match &attempt.stage {
            Stage::SaeAssociating(accepted) => Some(held_pmk(&accepted.pmk)),
            Stage::Associating if target.pmksa => self
                .pmksa
                .find(&bssid, &attempt.network, now)
                .map(|(pmk, _)| held_pmk(pmk)),
            Stage::Associating => ctx
                .profile(&attempt.network)
                .and_then(Profile::pmk)
                .map(held_pmk),
            _ => return,
        };
        let (Some(pmk), Some(ap_rsne)) = (pmk, target.bss.rsne.clone()) else {
            self.fail_tidily(now, JoinFailure::Unsupported, 0);
            return;
        };
        if let Some((asked, sent)) = target.rewritten(request) {
            self.events.push_back(StationEvent::RequestRewritten {
                network: attempt.network,
                asked: asked.to_vec(),
                sent: sent.to_vec(),
            });
        }
        let Some(negotiated) = target.go_by(asked, request) else {
            self.fail_tidily(now, JoinFailure::DeviceFault, 0);
            return;
        };
        let config = HandshakeConfig {
            akm: negotiated.akm,
            pairwise: negotiated.pairwise,
            group: negotiated.group,
            group_mgmt: negotiated.group_mgmt,
            aa: bssid,
            spa: target.address,
            own_ies: core::mem::take(&mut target.ies),
            ap_rsne,
            ap_rsnxe: target.bss.rsnxe.clone(),
        };
        attempt.stage = Stage::Handshake(Box::new(Supplicant::new(config, &pmk)));
        attempt.set_deadline(now.saturating_add(HANDSHAKE_DEADLINE_NS));
        let early = attempt.early.take();
        self.changed();
        if let Some(frame) = early {
            self.eapol_rx(ctx, join, &frame);
        }
    }

    /// Open the port, carrying the handshake's supplicant into the link.
    pub(super) fn open_port(&mut self, now_ns: u64, supplicant: Option<Box<Supplicant>>) {
        let Some(mut attempt) = self.take_attempt() else {
            return;
        };
        let join = attempt.join;
        let attachment = AttachedTo {
            roam: attempt.roam,
            network: self.network_id(&attempt.network),
        };
        if self
            .queue(
                &WlanChannelRequest::OpenPort { join, attachment },
                Purpose::Port { join },
            )
            .is_err()
        {
            self.phase = Phase::Joining(attempt);
            self.fail_tidily(now_ns, JoinFailure::DeviceFault, 0);
            return;
        }
        attempt.stage = Stage::Opening(supplicant);
        self.phase = Phase::Joining(attempt);
    }

    pub(super) fn port_opened(&mut self, ctx: &mut Ctx<'_>, join: u32) {
        if !matches!(
            self.attempt_for(join).map(|attempt| &attempt.stage),
            Some(Stage::Opening(_))
        ) {
            return;
        }
        let Some(attempt) = self.take_attempt() else {
            return;
        };
        let Attempt {
            number,
            network,
            roam,
            stage: Stage::Opening(supplicant),
            target: Some(target),
            ..
        } = *attempt
        else {
            return;
        };
        let now = ctx.now_ns;
        self.avoid.retain(|avoid| avoid.bssid != target.bss.bssid);
        self.trust(&network);
        self.scan_interval_ns = SCAN_INTERVAL_MIN_NS;
        self.next_scan_ns = None;
        self.outcome = JoinOutcome::Connected;
        self.failure = JoinFailure::None;
        self.failure_code = 0;
        self.events.push_back(StationEvent::Connected {
            join: number,
            network,
            bssid: target.bss.bssid,
            roam,
            akm: target.negotiated.map(|negotiated| negotiated.akm),
        });
        let signal_dbm = target.bss.signal_dbm;
        self.phase = Phase::Connected(Box::new(Link {
            number,
            join,
            network,
            width: target.bss.width,
            bss: target.bss,
            negotiated: target.negotiated,
            supplicant,
            address: target.address,
            private: target.private,
            signal_dbm,
            tx_rate_kbps: 0,
            since_ns: now,
            scan: None,
            roam_next_ns: None,
            roam_interval_ns: ROAM_SCAN_MIN_NS,
            signal_poll_ns: None,
            armed: None,
        }));
        if self.info.features.contains(DeviceFeatures::POWER_SAVE) {
            // Neither request carries a field to bound.
            let _ = self.queue(
                &WlanChannelRequest::PowerSave { on: true },
                Purpose::Setting,
            );
        }
        let _ = self.queue(&WlanChannelRequest::Signal, Purpose::Signal);
        self.signal_moved(now, signal_dbm);
        self.changed();
        if self.pending_scan {
            self.pending_scan = false;
            self.start_link_scan(ctx, ScanKind::Requested);
        }
    }

    pub(super) fn eapol_rx(&mut self, ctx: &mut Ctx<'_>, join: u32, frame: &[u8]) {
        let outcome = match &mut self.phase {
            Phase::Joining(attempt) if attempt.join == join => {
                let network = attempt.network;
                match &mut attempt.stage {
                    // While the port opens the AP may still be resending
                    // message 3, its message 4 lost: it is answered.
                    Stage::Handshake(supplicant) | Stage::Opening(Some(supplicant)) => {
                        key_outcome(network, supplicant.on_frame(frame, ctx.rng))
                    }
                    Stage::Associating | Stage::SaeAssociating(_) => {
                        attempt.early = Some(frame.to_vec());
                        return;
                    }
                    _ => return,
                }
            }
            Phase::Connected(link) if link.join == join => {
                let network = link.network;
                let Some(supplicant) = link.supplicant.as_mut() else {
                    return;
                };
                key_outcome(network, supplicant.on_frame(frame, ctx.rng))
            }
            _ => return,
        };
        match outcome {
            KeyOutcome::Step(network, step) => self.key_step(ctx.now_ns, join, network, &step),
            KeyOutcome::Unsafe => self.end_join(
                ctx.now_ns,
                join,
                JoinFailure::SecurityCheck,
                REASON_IE_IN_4WAY_DIFFERS,
            ),
            KeyOutcome::Broken => {
                self.end_join(ctx.now_ns, join, JoinFailure::Refused, REASON_UNSPECIFIED);
            }
            KeyOutcome::Discard => {}
        }
    }

    pub(super) fn key_step(&mut self, now_ns: u64, join: u32, network: NetworkKey, step: &KeyStep) {
        let mut queued = Ok(());
        if let Some(reply) = &step.reply {
            queued = self.queue(
                &WlanChannelRequest::EapolTx { join, frame: reply },
                Purpose::Join { join },
            );
        }
        for install in &step.installs {
            if queued.is_ok() {
                queued = self.queue(
                    &WlanChannelRequest::SetKey {
                        join,
                        key: install.params(),
                    },
                    Purpose::Join { join },
                );
            }
        }
        if queued.is_err() {
            self.end_join(now_ns, join, JoinFailure::DeviceFault, REASON_UNSPECIFIED);
            return;
        }
        if step.wpa3_only {
            self.events.push_back(StationEvent::Wpa3Only { network });
        }
        if !step.authorized {
            return;
        }
        let supplicant = self.attempt_for(join).and_then(|attempt| {
            match core::mem::replace(&mut attempt.stage, Stage::Associating) {
                Stage::Handshake(supplicant) => Some(supplicant),
                other => {
                    attempt.stage = other;
                    None
                }
            }
        });
        if supplicant.is_some() {
            self.open_port(now_ns, supplicant);
        }
    }

    /// End the join `join` — the attempt in hand, or the link — for
    /// `failure`, telling the AP `reason`.
    pub(super) fn end_join(&mut self, now_ns: u64, join: u32, failure: JoinFailure, reason: u16) {
        match &self.phase {
            Phase::Joining(attempt) if attempt.join == join => self.fail_tidily(now_ns, failure, 0),
            Phase::Connected(link) if link.join == join => {
                let bssid = link.bss.bssid;
                self.tidy(reason);
                self.avoid_bss(bssid, now_ns);
                self.lose_link(now_ns, reason, false);
                if failure == JoinFailure::SecurityCheck {
                    self.failure = JoinFailure::SecurityCheck;
                }
            }
            _ => {}
        }
    }

    pub(super) fn join_failed(
        &mut self,
        ctx: &mut Ctx<'_>,
        join: u32,
        stage: JoinStage,
        status: u16,
    ) {
        let Some(attempt) = self.attempt_for(join) else {
            return;
        };
        let cached = attempt.target.as_ref().is_some_and(|target| target.pmksa);
        if status == INVALID_PMKID && cached && !attempt.pmksa_refused {
            let Some(mut attempt) = self.take_attempt() else {
                return;
            };
            let Some(target) = attempt.target.take() else {
                return;
            };
            self.pmksa.remove(&target.bss.bssid);
            attempt.pmksa_refused = true;
            attempt.join = self.next_join();
            self.join_target(ctx, attempt, target.bss, target.negotiated);
            return;
        }
        let failure = match (stage, status) {
            (JoinStage::Timeout, _) | (JoinStage::Auth | JoinStage::Assoc, 0) => {
                JoinFailure::NoAnswer
            }
            (JoinStage::Security, _) => JoinFailure::WrongPassphrase,
            (JoinStage::Auth | JoinStage::Assoc, _) => JoinFailure::Refused,
        };
        if let Some(attempt) = self.take_attempt() {
            self.fail(ctx.now_ns, &attempt, failure, status);
        }
    }

    pub(super) fn disassociated(&mut self, now_ns: u64, join: u32, reason: u16, by_peer: bool) {
        match &self.phase {
            Phase::Connected(link) if link.join == join => self.lose_link(now_ns, reason, by_peer),
            Phase::Joining(attempt) if attempt.join == join && attempt.target.is_some() => {
                // An AP that cannot verify a PSK station's message 2 ends the
                // handshake: the passphrase is the one thing that differs,
                // unless the AP says the elements do.
                let wrong = by_peer
                    && reason != REASON_IE_IN_4WAY_DIFFERS
                    && attempt.psk()
                    && matches!(&attempt.stage, Stage::Handshake(supplicant)
                        if supplicant.message_1_answers() > 0 && !supplicant.completed());
                let failure = match (wrong, by_peer) {
                    (true, _) => JoinFailure::WrongPassphrase,
                    (false, true) => JoinFailure::Refused,
                    (false, false) => JoinFailure::NoAnswer,
                };
                if let Some(attempt) = self.take_attempt() {
                    self.fail(now_ns, &attempt, failure, reason);
                }
            }
            _ => {}
        }
    }
}
