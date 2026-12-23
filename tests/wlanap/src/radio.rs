//! A simulated full-MAC radio serving `wlanchan-v1`, and the access points
//! around it: what the station engine's tests and the simulated driver run
//! against.
//!
//! [`SimRadio`] is a [`Radio`]: a driver serves it through
//! `tairix_wlanchan`'s server exactly as it would a real radio, and the
//! events it raises go out through the server's reports. The access points
//! run the real handshakes — the authenticator's 4-way and group key
//! handshakes, SAE's responder — and remember the PMKs SAE gave them, so a
//! cached PMK is honoured or refused as an AP would.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::cell::OnceCell;

use tairix_abi::driver::net::AttachedTo;
use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::wlan_channel::{
    BssRecord, ChannelFlags, DeviceFeatures, DeviceInfo, JoinAuth, JoinParams, JoinStage, KeyKind,
    KeyParams, RegChannel, RegChannels, ScanRequest, ScanStatus, SignalReport, WlanEvent,
    WLAN_EVENT_MAX,
};
use tairix_abi::wlan::{
    Akm, AkmSet, Band, BandSet, Channel, ChannelWidth, Cipher, CipherSet, Ssid,
};
use tairix_abi::Errno;
use tairix_crypto::ieee80211::{psk_from_passphrase, PMK_LEN};
use tairix_wlan::ie;
use tairix_wlan::rsn::Rsne;
use tairix_wlan::status::{INVALID_PMKID, REASON_4WAY_TIMEOUT, SAE_HASH_TO_ELEMENT};
use tairix_wlanchan::{Radio, Reports};

use crate::authenticator::{ApError, Authenticator, AuthenticatorConfig, GroupKeys};
use crate::beacon::{self, ApSecurity};
use crate::sae::Responder;
use crate::Stream;

/// The group keys every simulated AP hands out first.
pub const GROUPS: GroupKeys = GroupKeys {
    gtk_index: 1,
    gtk: [0x61; 16],
    igtk_index: 4,
    igtk: [0x71; 16],
};

/// Message 2s an AP takes that do not verify before it gives up on the
/// station, as hostapd's retries do.
const MIC_FAILURES_TOLERATED: u8 = 2;

/// The reason hostapd leaves a station for at once when its message 2 does
/// not repeat its association request: the previous authentication is no
/// longer valid.
const REASON_PREV_AUTH_NOT_VALID: u16 = 2;

/// A typical radio: both bands, every cipher and AKM, and `features`.
///
/// # Panics
///
/// Never: its channels are valid and fewer than a radio lists.
#[must_use]
pub fn radio_info(features: DeviceFeatures) -> DeviceInfo {
    let channels: Vec<RegChannel> = [
        (Band::Ghz2_4, 1),
        (Band::Ghz2_4, 6),
        (Band::Ghz2_4, 11),
        (Band::Ghz5, 36),
        (Band::Ghz5, 149),
    ]
    .into_iter()
    .map(|(band, number)| RegChannel {
        channel: Channel::new(band, number).expect("a valid channel"),
        flags: ChannelFlags::empty(),
        max_power_dbm: 20,
    })
    .collect();
    DeviceInfo {
        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 0x10, 0x20, 0x30]),
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        ciphers: Cipher::ALL
            .into_iter()
            .fold(CipherSet::EMPTY, CipherSet::with),
        akms: Akm::ALL.into_iter().fold(AkmSet::EMPTY, AkmSet::with),
        features,
        max_scan_ssids: 4,
        country: *b"XX",
        channels: RegChannels::new(&channels).expect("five channels fit a radio's list"),
    }
}

/// A simulated access point.
#[derive(Clone, Debug)]
pub struct SimAp {
    /// Its address.
    pub bssid: MacAddress,
    ssid: Vec<u8>,
    /// Its channel.
    pub channel: Channel,
    /// How it is secured.
    pub security: ApSecurity,
    passphrase: Vec<u8>,
    /// The PSK its passphrase and name derive, once a station needs it.
    psk: OnceCell<[u8; PMK_LEN]>,
    /// The signal the radio hears it at.
    pub signal_dbm: i8,
    /// It beacons no name, answering only a probe that names it.
    pub hidden: bool,
    /// It can be heard at all.
    pub in_range: bool,
    /// It refuses association with this status.
    pub refuse: Option<u16>,
    /// Its message 3 carries this security's RSNE rather than its beacon's:
    /// an impostor's tell.
    pub forged: Option<ApSecurity>,
    /// Its message 3 ends transition mode with these bits.
    pub transition_disable: Option<u8>,
    /// It is heard but answers nothing a station sends it.
    pub mute: bool,
}

impl SimAp {
    /// An AP heard at −50 dBm.
    #[must_use]
    pub fn new(
        bssid: [u8; 6],
        ssid: &[u8],
        channel: Channel,
        security: ApSecurity,
        passphrase: &[u8],
    ) -> Self {
        Self {
            bssid: MacAddress::new(bssid),
            ssid: ssid.to_vec(),
            channel,
            security,
            passphrase: passphrase.to_vec(),
            psk: OnceCell::new(),
            signal_dbm: -50,
            hidden: false,
            in_range: true,
            refuse: None,
            forged: None,
            transition_disable: None,
            mute: false,
        }
    }

    /// The same AP with another passphrase.
    #[must_use]
    pub fn with_passphrase(self, passphrase: &[u8]) -> Self {
        Self {
            passphrase: passphrase.to_vec(),
            psk: OnceCell::new(),
            ..self
        }
    }

    /// Its network's name.
    #[must_use]
    pub fn ssid(&self) -> &[u8] {
        &self.ssid
    }

    fn psk(&self) -> [u8; PMK_LEN] {
        *self.psk.get_or_init(|| {
            let mut pmk = [0u8; PMK_LEN];
            psk_from_passphrase(&self.passphrase, &self.ssid, &mut pmk);
            pmk
        })
    }

    fn h2e(&self) -> bool {
        matches!(
            self.security,
            ApSecurity::Wpa3 { h2e: true } | ApSecurity::Transition { h2e: true }
        )
    }
}

/// A key the host installed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Installed {
    /// The join it was installed for.
    pub join: u32,
    /// Which key.
    pub kind: KeyKind,
    /// Its index.
    pub index: u8,
    /// The key.
    pub key: Vec<u8>,
}

/// A scan the host asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scanned {
    /// Whether it probed rather than only listened.
    pub active: bool,
    /// The address it went from.
    pub address: Option<MacAddress>,
    /// The names it probed for.
    pub ssids: Vec<Ssid>,
}

/// A join the host asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Joined {
    /// Its id.
    pub join: u32,
    /// The AP.
    pub bssid: MacAddress,
    /// The address it went from.
    pub address: Option<MacAddress>,
    /// The AKM.
    pub akm: Option<Akm>,
    /// Who authenticated: 0 open, 1 host SAE, 2 offloaded SAE.
    pub auth: u8,
    /// A cached PMK was named.
    pub pmkid: bool,
}

/// One join's state on the AP side.
struct Session {
    join: u32,
    ap: usize,
    sta: MacAddress,
    akm: Option<Akm>,
    pairwise: Option<Cipher>,
    group: Option<Cipher>,
    group_mgmt: Option<Cipher>,
    /// The elements its association request carried.
    request: Vec<u8>,
    sae: Option<Responder>,
    authenticator: Option<Authenticator>,
    mic_failures: u8,
    port: Option<AttachedTo>,
}

/// A controlled port standing open.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Port {
    /// The join that opened it.
    pub join: u32,
    /// The address the station joined from, which its frames carry.
    pub address: MacAddress,
    /// What the host said the attachment is to.
    pub attachment: AttachedTo,
}

/// A radio operation, for the hooks that make the radio misbehave.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Op {
    /// [`Radio::scan`].
    Scan,
    /// [`Radio::join`].
    Join,
    /// [`Radio::auth_tx`].
    AuthTx,
    /// [`Radio::auth_done`].
    AuthDone,
    /// [`Radio::eapol_tx`].
    EapolTx,
    /// [`Radio::set_key`].
    SetKey,
    /// [`Radio::open_port`].
    OpenPort,
    /// [`Radio::set_radio`].
    Radio,
    /// [`Radio::set_thresholds`].
    Thresholds,
}

/// What goes wrong with a handshake's frames on their way.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HandshakeFault {
    /// Every first frame reaches the host before the word of the association
    /// it follows.
    FirstEarly,
    /// The next message 4 is lost on the air, so the AP sends message 3
    /// again.
    Message4Lost,
}

/// What becomes of the host's RSNE in the radio's association requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RequestRsne {
    /// It is carried, and reported.
    Carried,
    /// It is carried, but the radio cannot say what its requests carried.
    Untold,
    /// This whole element is carried and reported in its place, by a
    /// firmware that writes its own.
    Replaced(Vec<u8>),
}

/// A simulated full-MAC radio.
pub struct SimRadio {
    info: DeviceInfo,
    /// The access points around it.
    pub aps: Vec<SimAp>,
    rng: Stream,
    session: Option<Session>,
    raised: VecDeque<Vec<u8>>,
    pmksa: Vec<(MacAddress, MacAddress, [u8; 16], [u8; 32])>,
    thresholds: Option<(i8, i8)>,
    /// An operation it refuses, with an error.
    pub refuse: Option<(Op, Errno)>,
    /// An operation on which it leaves the join in hand as a lost
    /// association does: raising the AP's departure for this reason and
    /// answering stale.
    pub leave_on: Option<(Op, u16)>,
    /// It takes scans and never finishes them, as a wedged radio does.
    pub wedged_scans: bool,
    /// What goes wrong with a handshake's frames.
    pub handshake_fault: Option<HandshakeFault>,
    /// What becomes of the host's RSNE in its association requests.
    pub request_rsne: RequestRsne,
    /// Keys installed.
    pub keys: Vec<Installed>,
    /// Scans asked for.
    pub scans: Vec<Scanned>,
    /// Joins asked for.
    pub joins: Vec<Joined>,
    /// Ports opened, with what they meant.
    pub ports: Vec<(u32, AttachedTo)>,
    /// Departures asked for, by reason.
    pub disconnects: Vec<u16>,
    /// The country last applied.
    pub country: Option<[u8; 2]>,
    /// Signal reports asked for.
    pub signal_reads: usize,
    /// SAE bodies the host sent.
    pub auth_frames: usize,
    /// The SAE exchanges begun, each by hash-to-element or not.
    pub sae_h2e: Vec<bool>,
    /// Whether it is on.
    pub on: bool,
}

impl SimRadio {
    /// A radio with `info` among `aps`, its draws from `seed`.
    #[must_use]
    pub fn new(info: DeviceInfo, aps: Vec<SimAp>, seed: u64) -> Self {
        Self {
            info,
            aps,
            rng: Stream::new(seed),
            session: None,
            raised: VecDeque::new(),
            pmksa: Vec::new(),
            thresholds: None,
            refuse: None,
            leave_on: None,
            wedged_scans: false,
            handshake_fault: None,
            request_rsne: RequestRsne::Carried,
            keys: Vec::new(),
            scans: Vec::new(),
            joins: Vec::new(),
            ports: Vec::new(),
            disconnects: Vec::new(),
            country: None,
            signal_reads: 0,
            auth_frames: 0,
            sae_h2e: Vec::new(),
            on: false,
        }
    }

    /// The AP it is associated with.
    #[must_use]
    pub fn associated(&self) -> Option<MacAddress> {
        self.session
            .as_ref()
            .map(|session| self.aps[session.ap].bssid)
    }

    /// The controlled port the join in hand opened, while it stands open:
    /// what a radio's data path admits frames by.
    #[must_use]
    pub fn port(&self) -> Option<Port> {
        let session = self.session.as_ref()?;
        session.port.map(|attachment| Port {
            join: session.join,
            address: session.sta,
            attachment,
        })
    }

    /// Whether the AP joined has verified the station's message 4.
    #[must_use]
    pub fn handshake_done(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|session| session.authenticator.as_ref())
            .is_some_and(Authenticator::done)
    }

    /// Forget every PMK the APs cached, as an AP restarted would.
    pub fn forget_pmksa(&mut self) {
        self.pmksa.clear();
    }

    /// Keep every cached PMKID, but under another PMK, as an AP whose cache
    /// outlived the key it named would: it accepts the PMKID and fails the
    /// handshake.
    pub fn stale_pmksa(&mut self) {
        for (.., pmk) in &mut self.pmksa {
            *pmk = [0xee; 32];
        }
    }

    /// The signal thresholds the host armed.
    #[must_use]
    pub const fn thresholds(&self) -> Option<(i8, i8)> {
        self.thresholds
    }

    /// Raise `event`; it goes out at the next [`Radio::report`].
    pub fn raise(&mut self, event: &WlanEvent<'_>) {
        let mut frame = [0u8; WLAN_EVENT_MAX];
        if let Ok(len) = event.encode(&mut frame) {
            self.raised.push_back(frame[..len].to_vec());
        }
    }

    /// The AP the radio is joined to sends `reason` and leaves it.
    pub fn deauthenticate(&mut self, reason: u16) {
        if let Some(session) = self.session.take() {
            self.raise(&WlanEvent::Disassociated {
                join: session.join,
                reason,
                by_peer: true,
            });
        }
    }

    /// The AP at `bssid` is heard at `signal_dbm`, reported when it crosses
    /// an armed threshold of the link.
    pub fn set_signal(&mut self, bssid: MacAddress, signal_dbm: i8) {
        let Some(at) = self.aps.iter().position(|ap| ap.bssid == bssid) else {
            return;
        };
        let before = self.aps[at].signal_dbm;
        self.aps[at].signal_dbm = signal_dbm;
        let joined = self
            .session
            .as_ref()
            .is_some_and(|session| session.ap == at && session.port.is_some());
        if let (true, Some((low, high))) = (joined, self.thresholds) {
            let crossed =
                (before >= low && signal_dbm < low) || (before <= high && signal_dbm > high);
            if crossed {
                self.raise(&WlanEvent::Signal { signal_dbm });
            }
        }
    }

    /// The joined AP re-keys its group with `groups`.
    pub fn rekey_group(&mut self, groups: GroupKeys) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let join = session.join;
        let Some(authenticator) = session.authenticator.as_mut() else {
            return;
        };
        let frame = authenticator.rekey_group(groups);
        self.raise(&WlanEvent::EapolRx {
            join,
            frame: &frame,
        });
    }

    /// Apply the misbehaviour hooks to `op`.
    fn gate(&mut self, op: Op) -> Result<(), Errno> {
        if let Some((refused, errno)) = self.refuse {
            if refused == op {
                return Err(errno);
            }
        }
        if let Some((_, reason)) = self
            .leave_on
            .take_if(|(on, _)| *on == op && self.session.is_some())
        {
            self.deauthenticate(reason);
            return Err(Errno::Stale);
        }
        Ok(())
    }

    fn current(&self, join: u32) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.join == join)
    }

    /// What the association request carries of a join's `ies` after its own
    /// SSID and rates: every element, or the RSNE alone from a radio that
    /// sends no more.
    fn request(&self, ssid: &Ssid, ies: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        // An SSID and eight rates are within an element.
        let _ = ie::push(&mut out, ie::id::SSID, ssid.as_bytes());
        let _ = ie::push(&mut out, ie::id::SUPPORTED_RATES, &beacon::RATES);
        for element in ie::elements(ies).map_while(Result::ok) {
            match &self.request_rsne {
                RequestRsne::Replaced(own) if element.id == ie::id::RSN => {
                    out.extend_from_slice(own);
                }
                _ if element.id == ie::id::RSN
                    || self.info.features.contains(DeviceFeatures::JOIN_ELEMENTS) =>
                {
                    out.extend_from_slice(element.raw);
                }
                _ => {}
            }
        }
        out
    }

    /// Report the association of `join` with `bssid` by `request`.
    fn raise_associated(&mut self, join: u32, bssid: MacAddress, request: &[u8]) {
        let request = if self.request_rsne == RequestRsne::Untold {
            &[]
        } else {
            request
        };
        self.raise(&WlanEvent::Associated {
            join,
            bssid,
            request,
        });
    }

    fn begin_join(&mut self, join: &JoinParams<'_>) {
        self.session = None;
        let auth = match join.auth {
            JoinAuth::Open => 0,
            JoinAuth::SaeHost => 1,
            JoinAuth::SaeOffload { .. } => 2,
        };
        let pmkids = rsne_of(join.ies)
            .map(|rsne| rsne.pmkids().to_vec())
            .unwrap_or_default();
        self.joins.push(Joined {
            join: join.join,
            bssid: join.bssid,
            address: join.address,
            akm: join.akm,
            auth,
            pmkid: !pmkids.is_empty(),
        });
        let Some(at) = self
            .aps
            .iter()
            .position(|ap| ap.bssid == join.bssid && ap.in_range)
        else {
            self.raise(&WlanEvent::JoinFailed {
                join: join.join,
                stage: JoinStage::Timeout,
                status: 0,
            });
            return;
        };
        if self.aps[at].mute && join.auth != JoinAuth::SaeHost {
            return;
        }
        if let Some(code) = self.aps[at].refuse {
            self.raise(&WlanEvent::JoinFailed {
                join: join.join,
                stage: JoinStage::Assoc,
                status: code,
            });
            return;
        }
        let sta = join.address.unwrap_or(self.info.permanent);
        let request = self.request(&join.ssid, join.ies);
        let protects = rsne_of(&request).is_some_and(|rsne| rsne.mfp_capable());
        self.session = Some(Session {
            join: join.join,
            ap: at,
            sta,
            akm: join.akm,
            pairwise: join.pairwise,
            group: join.group,
            group_mgmt: join.group_mgmt.filter(|_| protects),
            request: request.clone(),
            sae: None,
            authenticator: None,
            mic_failures: 0,
            port: None,
        });
        let bssid = join.bssid;
        match (join.auth, join.akm) {
            (JoinAuth::Open, None) => self.raise_associated(join.join, bssid, &request),
            (JoinAuth::Open, Some(Akm::Sae)) => {
                let cached = self
                    .pmksa
                    .iter()
                    .find(|(ap, station, pmkid, _)| {
                        *ap == bssid && *station == sta && pmkids.contains(pmkid)
                    })
                    .map(|(.., pmk)| *pmk);
                self.join_cached(join.join, cached);
            }
            (JoinAuth::Open, Some(_)) => {
                let pmk = self.aps[at].psk();
                self.associate(pmk);
            }
            (JoinAuth::SaeHost, _) => self.raise(&WlanEvent::AuthStart {
                join: join.join,
                bssid,
            }),
            (JoinAuth::SaeOffload { password }, _) => {
                let right = password == self.aps[at].passphrase.as_slice();
                self.join_offloaded(join.join, bssid, &request, right);
            }
        }
    }

    /// Associate on a cached PMK the AP holds, or refuse the PMKID.
    fn join_cached(&mut self, join: u32, cached: Option<[u8; 32]>) {
        if let Some(pmk) = cached {
            self.associate(pmk);
        } else {
            self.session = None;
            self.raise(&WlanEvent::JoinFailed {
                join,
                stage: JoinStage::Assoc,
                status: INVALID_PMKID,
            });
        }
    }

    /// The firmware's own SAE and 4-way handshake, with the `right` password
    /// or not.
    fn join_offloaded(&mut self, join: u32, bssid: MacAddress, request: &[u8], right: bool) {
        if right {
            self.raise_associated(join, bssid, request);
            self.raise(&WlanEvent::PortAuthorized { join });
        } else {
            self.session = None;
            self.raise(&WlanEvent::JoinFailed {
                join,
                stage: JoinStage::Security,
                status: 0,
            });
        }
    }

    /// Associate the session's station and start the 4-way handshake under
    /// `pmk`.
    fn associate(&mut self, pmk: [u8; 32]) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let ap = &self.aps[session.ap];
        let (Some(akm), Some(pairwise), Some(group)) =
            (session.akm, session.pairwise, session.group)
        else {
            return;
        };
        let beaconed = ap.forged.unwrap_or(ap.security);
        let config = AuthenticatorConfig {
            akm,
            pairwise,
            group,
            group_mgmt: session.group_mgmt,
            aa: ap.bssid,
            spa: session.sta,
            pmk,
            ap_rsne: beacon::rsne(beaconed).unwrap_or_default(),
            ap_rsnxe: beacon::rsnxe(beaconed),
            sta_ies: [ie::id::RSN, ie::id::RSNX]
                .into_iter()
                .filter_map(|id| ie::first(&session.request, id))
                .flat_map(|element| element.raw.iter().copied())
                .collect(),
        };
        let mut authenticator = Authenticator::new(config, GROUPS, &mut self.rng);
        if let Some(bits) = ap.transition_disable {
            authenticator = authenticator.with_transition_disable(bits);
        }
        let first = authenticator.message_1();
        let (join, bssid) = (session.join, ap.bssid);
        let request = session.request.clone();
        session.authenticator = Some(authenticator);
        let handshake = WlanEvent::EapolRx {
            join,
            frame: &first,
        };
        if self.handshake_fault == Some(HandshakeFault::FirstEarly) {
            self.raise(&handshake);
            self.raise_associated(join, bssid, &request);
        } else {
            self.raise_associated(join, bssid, &request);
            self.raise(&handshake);
        }
    }
}

/// The RSNE of the list `ies`, if it has one that parses.
fn rsne_of(ies: &[u8]) -> Option<Rsne> {
    ie::first(ies, ie::id::RSN).and_then(|element| Rsne::parse(element.body).ok())
}

impl Radio for SimRadio {
    fn info(&self) -> DeviceInfo {
        self.info
    }

    fn scan(&mut self, scan: &ScanRequest, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.gate(Op::Scan)?;
        self.scans.push(Scanned {
            active: scan.active,
            address: scan.address,
            ssids: scan.ssids().to_vec(),
        });
        if self.wedged_scans {
            return Ok(());
        }
        for ap in self.aps.iter().filter(|ap| ap.in_range) {
            let named = !ap.hidden
                || scan
                    .ssids()
                    .iter()
                    .any(|ssid| ssid.as_bytes() == ap.ssid.as_slice());
            let ssid: &[u8] = if named { &ap.ssid } else { &[] };
            let ies = beacon::elements(ssid, ap.channel.number(), ap.security);
            reports.heard(&BssRecord {
                bssid: ap.bssid,
                channel: ap.channel,
                signal_dbm: ap.signal_dbm,
                beacon_interval: 100,
                capability: beacon::capability(ap.security),
                age_ms: 0,
                ies: &ies,
            })?;
        }
        self.raise(&WlanEvent::ScanDone {
            id: scan.id,
            status: ScanStatus::Complete,
        });
        self.report(reports);
        Ok(())
    }

    fn join(&mut self, join: &JoinParams<'_>, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.gate(Op::Join)?;
        self.begin_join(join);
        self.report(reports);
        Ok(())
    }

    fn auth_tx(&mut self, join: u32, body: &[u8], reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.gate(Op::AuthTx)?;
        let Some(session) = self.session.as_mut().filter(|session| session.join == join) else {
            return Err(Errno::Stale);
        };
        self.auth_frames += 1;
        let ap = &self.aps[session.ap];
        if !ap.mute {
            if session.sae.is_none() {
                let h2e = body.get(4..6) == Some(&SAE_HASH_TO_ELEMENT.to_le_bytes()) && ap.h2e();
                self.sae_h2e.push(h2e);
                session.sae = Some(Responder::new(
                    &ap.bssid,
                    &session.sta,
                    &ap.ssid,
                    &ap.passphrase,
                    h2e,
                    &mut self.rng,
                ));
            }
            if let Some(Ok(answers)) = session
                .sae
                .as_mut()
                .map(|responder| responder.on_frame(body))
            {
                for answer in answers {
                    self.raise(&WlanEvent::AuthRx {
                        join,
                        body: &answer,
                    });
                }
            }
        }
        self.report(reports);
        Ok(())
    }

    fn auth_done(
        &mut self,
        join: u32,
        status: u16,
        pmkid: &[u8; 16],
        reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.gate(Op::AuthDone)?;
        let Some(session) = self.session.as_mut().filter(|session| session.join == join) else {
            return Err(Errno::Stale);
        };
        let accepted = session
            .sae
            .as_ref()
            .and_then(|responder| responder.pmkid().zip(responder.pmk()))
            .filter(|(id, _)| id == pmkid);
        match (status, accepted) {
            (0, Some((id, pmk))) => {
                let (bssid, sta) = (self.aps[session.ap].bssid, session.sta);
                self.pmksa
                    .retain(|(ap, station, ..)| !(*ap == bssid && *station == sta));
                self.pmksa.push((bssid, sta, id, pmk));
                self.associate(pmk);
            }
            _ => self.session = None,
        }
        self.report(reports);
        Ok(())
    }

    fn eapol_tx(
        &mut self,
        join: u32,
        frame: &[u8],
        reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.gate(Op::EapolTx)?;
        let Some(session) = self.session.as_mut().filter(|session| session.join == join) else {
            return Err(Errno::Stale);
        };
        let Some(authenticator) = session.authenticator.as_mut() else {
            return Err(Errno::OutOfRange);
        };
        let lost = self.handshake_fault.take_if(|fault| {
            *fault == HandshakeFault::Message4Lost && authenticator.awaits_message_4()
        });
        if lost.is_some() {
            let again = authenticator.message_3();
            self.raise(&WlanEvent::EapolRx {
                join,
                frame: &again,
            });
            self.report(reports);
            return Ok(());
        }
        match authenticator.on_frame(frame) {
            Ok(Some(reply)) => self.raise(&WlanEvent::EapolRx {
                join,
                frame: &reply,
            }),
            Ok(None) | Err(ApError::Unexpected) => {}
            Err(ApError::Mismatch) => self.deauthenticate(REASON_PREV_AUTH_NOT_VALID),
            Err(ApError::Mic) => {
                session.mic_failures += 1;
                if session.mic_failures > MIC_FAILURES_TOLERATED {
                    self.deauthenticate(REASON_4WAY_TIMEOUT);
                } else {
                    let again = authenticator.message_1();
                    self.raise(&WlanEvent::EapolRx {
                        join,
                        frame: &again,
                    });
                }
            }
        }
        self.report(reports);
        Ok(())
    }

    fn set_key(&mut self, join: u32, key: &KeyParams<'_>) -> Result<(), Errno> {
        self.gate(Op::SetKey)?;
        if !self.current(join) {
            return Err(Errno::Stale);
        }
        self.keys.push(Installed {
            join,
            kind: key.kind,
            index: key.index,
            key: key.key.to_vec(),
        });
        Ok(())
    }

    fn open_port(&mut self, join: u32, attachment: AttachedTo) -> Result<(), Errno> {
        self.gate(Op::OpenPort)?;
        let session = self
            .session
            .as_mut()
            .filter(|session| session.join == join)
            .ok_or(Errno::Stale)?;
        session.port = Some(attachment);
        self.ports.push((join, attachment));
        Ok(())
    }

    fn disconnect(&mut self, reason: u16) -> Result<(), Errno> {
        self.disconnects.push(reason);
        self.session = None;
        Ok(())
    }

    fn set_radio(&mut self, on: bool) -> Result<(), Errno> {
        self.gate(Op::Radio)?;
        self.on = on;
        if !on {
            self.session = None;
        }
        Ok(())
    }

    fn set_country(&mut self, alpha2: [u8; 2]) -> Result<(), Errno> {
        self.country = Some(alpha2);
        Ok(())
    }

    fn set_power_save(&mut self, _on: bool) -> Result<(), Errno> {
        Ok(())
    }

    fn signal(&mut self) -> Result<SignalReport, Errno> {
        self.signal_reads += 1;
        let signal_dbm = self
            .session
            .as_ref()
            .map_or(-127, |session| self.aps[session.ap].signal_dbm);
        Ok(SignalReport {
            signal_dbm,
            noise_dbm: -95,
            tx_rate_kbps: 144_400,
            rx_rate_kbps: 130_000,
            width: Some(ChannelWidth::Mhz20),
        })
    }

    fn set_thresholds(&mut self, low_dbm: i8, high_dbm: i8) -> Result<(), Errno> {
        self.gate(Op::Thresholds)?;
        self.thresholds = Some((low_dbm, high_dbm));
        Ok(())
    }

    fn detach(&mut self) {
        self.session = None;
    }

    fn report(&mut self, reports: &mut Reports<'_>) {
        while let Some(frame) = self.raised.pop_front() {
            if let Ok(event) = WlanEvent::decode(&frame) {
                reports.post(&event);
            }
        }
    }
}
