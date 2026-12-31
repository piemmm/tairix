//! The driver-side per-request handler of the `netchan-v1` device-channel
//! contract (`plans/NETWORK.md` §2.3, N4d).
//!
//! [`NetChannelServer`] is the pure, host-testable engine a link-layer
//! driver *process* drives: the process owns the device (MMIO/DMA/IRQ) and
//! the call endpoint, and hands each decoded
//! [`NetChannelRequest`](tairix_abi::driver::net_channel::NetChannelRequest)
//! to this server, which turns it into the right
//! device action and the matching reply. The I/O — receiving the request,
//! mapping the granted frame region, sending the reply and the
//! receive-frames notify — stays in the crate's `serve` loop; the server
//! holds only the attach state and the ring/service logic, so the whole
//! control plane is exercised on the host against a mock [`Net`].
//!
//! # State machine
//!
//! A freshly-constructed server is **detached**: it answers
//! [`NetChannelRequest::Facts`](tairix_abi::driver::net_channel::NetChannelRequest::Facts)
//! (so the stack can size the ring geometry) and refuses
//! [`NetChannelRequest::Service`](tairix_abi::driver::net_channel::NetChannelRequest::Service)
//! with [`Errno::NotConnected`].
//! [`NetChannelRequest::Attach`](tairix_abi::driver::net_channel::NetChannelRequest::Attach)
//! validates the offered geometry against the
//! device and moves the server to **attached**; from there
//! [`NetChannelServer::service_reply`] binds a [`FrameRings`] view over the
//! caller-mapped region and drives one [`Net::service`] doorbell.
//! [`NetChannelRequest::Detach`](tairix_abi::driver::net_channel::NetChannelRequest::Detach)
//! returns the server to detached.
//!
//! # Who may call
//!
//! The channel's kernel gate, `CAP_NET_RAW`, is held by the tools that open
//! echo sockets as well as by the network stack, so [`NetChannelServer::admit`]
//! answers the stack alone: a caller whose attested origin is not the stack's
//! service account is refused, and once a stack has attached so is any other
//! instance, save to ask the facts or to attach in its place as a restarted
//! stack does.
//!
//! # Fail closed
//!
//! Every reply is a fully-encoded `netchan-v1` frame. A service call before
//! attach, a region whose length does not match the agreed geometry, a
//! geometry too small to carry the device's frames, or any device fault is a
//! typed [`Errno`] carried in the reply's status word — never a panic, never
//! a partially-applied action.

use tairix_abi::driver::net::Net;
use tairix_abi::driver::net_channel::{
    self, encode_facts_reply, encode_service_reply, AttachParams, McastGroups, RxFilterPolicy,
    NET_CHANNEL_FACTS_REPLY_LEN, NET_CHANNEL_SERVICE_REPLY_LEN,
};
use tairix_abi::driver::net_ring::{FrameRings, LinkReport, RingGeometry, ServiceReport};
use tairix_abi::driver::BufferClass;
use tairix_abi::net::from_network_stack;
use tairix_abi::reply::{encode_status_reply, STATUS_REPLY_LEN};
use tairix_abi::time::NO_TIMEOUT_NS;
use tairix_abi::{Errno, Origin, ProcId};
use tairix_net::rxfilter::RxClassifier;

/// What [`NetChannelServer::watch_link`] did, and when it is next wanted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LinkWatch {
    /// The device's link was looked at.
    pub looked: bool,
    /// How long until it is to be again, in nanoseconds; [`NO_TIMEOUT_NS`]
    /// where it never is.
    pub wait_ns: u64,
}

/// What a driver's drain loop should do next, given the service report it
/// just saw.
///
/// The *policy* half of the interrupt path: whether the device's completion
/// sources may be re-armed is decided here, so it is exercised on the host,
/// while the serve loop supplies the mask-register write and the notify.
/// Getting it wrong is not a subtle bug — unmasking into a still-asserted
/// level condition spins the driver, and never unmasking wedges the device.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DrainStep {
    /// The device handed over frames — delivered *or* shed — and may have
    /// more; service it again.
    Continue,
    /// The shared receive ring filled while the device still had frames.
    /// The completion sources stay masked — that *is* the back-pressure —
    /// and the stack's next `Service`, issued after it drains, releases
    /// them.
    BackPressure,
    /// The device handed over everything it had, so its condition has
    /// cleared: re-arm the completion sources and stop.
    Quiet,
}

impl DrainStep {
    /// Classify one service report.
    #[must_use]
    pub const fn of(report: &ServiceReport) -> Self {
        if report.rx_ring_full {
            // Checked first: a full ring means frames are still in the
            // device however many were received, so the condition holds.
            Self::BackPressure
        } else if report.harvested == 0 {
            Self::Quiet
        } else {
            // Frames the pre-filter shed count as progress: the device
            // handed them over and may have more. Reading `received` here
            // would call a pass that shed everything "quiet" and re-arm, so
            // a burst of shed frames would cost one interrupt each.
            Self::Continue
        }
    }
}

/// Why a [`Drain`] left the device's completion sources masked, if it did.
///
/// Three causes, one state: whichever it was, the device raises no further
/// interrupt and only the stack's next `Service` can release or diagnose it.
/// Naming that state once keeps the three from drifting apart.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum Masked {
    /// Not masked: the device fell quiet and the sources were re-armed.
    #[default]
    No,
    /// The shared receive ring filled while the device still had frames.
    BackPressure,
    /// The round budget was spent while the device still had work.
    BudgetSpent,
    /// A service faulted, so re-arming would storm a broken device.
    Fault,
}

impl Masked {
    /// Whether the stack must issue a `Service` to release or diagnose the
    /// sources — the notify's back-pressure flag.
    #[must_use]
    pub const fn needs_release(self) -> bool {
        !matches!(self, Self::No)
    }

    /// Whether re-arming the completion sources is safe.
    ///
    /// Only a fault forbids it: re-arming into a device that just faulted
    /// would storm. Back-pressure does not — an unmasked source that is
    /// still asserted simply re-interrupts, and the interrupt path is the
    /// one that carries a release request to the stack. A caller with no
    /// other way to ask for a release must re-arm on this, or the sources
    /// stay down with nothing scheduled to lift them.
    #[must_use]
    pub const fn may_rearm(self) -> bool {
        !matches!(self, Self::Fault)
    }
}

/// What a [`Drain`] observed across a whole interrupt.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Drained {
    /// Any frame was received or transmitted.
    pub moved: bool,
    /// A pass reported the link, or its attachment, other than the drain began
    /// from: the stack must learn it, even when a flap left it as it was.
    pub link_changed: bool,
    /// The device's cumulative receive-pre-filter count as last reported.
    pub filtered: u64,
    /// Whether the completion sources were left masked, and why.
    pub masked: Masked,
}

/// What the driver's interrupt path must do after one service report.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DrainAction {
    /// Service the device again; the completion sources stay masked.
    Service,
    /// Unmask the completion sources and service once more before believing
    /// the device idle.
    UnmaskAndService,
    /// Re-mask the completion sources and service again: the look-once-more
    /// found work, so the drain resumes exactly as the interrupt entered.
    MaskAndService,
    /// Stop; [`Drain::outcome`] is final.
    Stop,
}

/// Which service call a [`Drain`] is interpreting.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Phase {
    /// An ordinary drain pass, sources masked.
    Masked,
    /// The look-once-more after unmasking.
    ReChecking,
}

/// The whole interrupt-path drain policy as a pure state machine: fold in
/// each [`ServiceReport`] and it answers what to do next and, at the end,
/// what the stack must be told.
///
/// The serve loop supplies only the I/O — the mask-register writes, the
/// `service` calls, the notify — so the policy is exercised on the host.
/// Getting it wrong is not a subtle bug: unmasking into a still-asserted
/// level condition spins the driver, and stopping while masked without
/// saying so wedges the interface.
pub struct Drain {
    outcome: Drained,
    previous: LinkReport,
    rounds_left: u32,
    phase: Phase,
}

impl Drain {
    /// Begin a drain against the link the previous pass reported, allowing
    /// `rounds` masked service passes.
    ///
    /// `rounds` is a fixed containment bound, not a capacity: a saturating
    /// flood must not pin the driver process in the drain loop and starve
    /// its call endpoint.
    #[must_use]
    pub const fn new(previous: LinkReport, rounds: u32) -> Self {
        Self {
            outcome: Drained {
                moved: false,
                link_changed: false,
                filtered: 0,
                masked: Masked::No,
            },
            previous,
            rounds_left: rounds,
            phase: Phase::Masked,
        }
    }

    /// Fold one service report in and decide the next step.
    pub fn observe(&mut self, report: &ServiceReport) -> DrainAction {
        self.outcome.moved |= report.received > 0 || report.transmitted > 0;
        self.outcome.link_changed |= report.link_report() != self.previous;
        self.outcome.filtered = report.filtered;
        match self.phase {
            Phase::Masked => match DrainStep::of(report) {
                DrainStep::BackPressure => {
                    self.outcome.masked = Masked::BackPressure;
                    DrainAction::Stop
                }
                DrainStep::Quiet => {
                    self.phase = Phase::ReChecking;
                    DrainAction::UnmaskAndService
                }
                DrainStep::Continue => self.spend(DrainAction::Service, Masked::BudgetSpent),
            },
            // Anything but quiet means the look-once-more found work, so the
            // drain resumes masked and the *next* pass classifies it; that
            // keeps one place deciding back-pressure.
            Phase::ReChecking => {
                if matches!(DrainStep::of(report), DrainStep::Quiet) {
                    DrainAction::Stop
                } else {
                    self.phase = Phase::Masked;
                    // The sources are up at this point, so a budget spent
                    // here strands nothing: the work the look-once-more
                    // found raises its own interrupt.
                    self.spend(DrainAction::MaskAndService, Masked::No)
                }
            }
        }
    }

    /// Fold a device fault in. The outcome is final and the caller masks the
    /// completion sources: re-arming into a device that just faulted would
    /// storm, and the stack is told because a masked source with nobody
    /// coming to release it is a permanently and silently dead interface.
    pub fn fault(&mut self) {
        self.outcome.masked = Masked::Fault;
    }

    /// What this drain observed. Final once [`observe`](Self::observe)
    /// returned [`DrainAction::Stop`] or [`fault`](Self::fault) was called.
    #[must_use]
    pub const fn outcome(&self) -> Drained {
        self.outcome
    }

    /// Charge one pass against the round budget, or stop reporting
    /// `exhausted` — the mask state the caller is actually left in.
    ///
    /// The bound must not silently wedge the interface: spent while the
    /// sources are down, the device will raise no further interrupt and only
    /// the stack's `Service` can release them, so it must be told. Stopping
    /// silently there is how an interface goes dead.
    fn spend(&mut self, action: DrainAction, exhausted: Masked) -> DrainAction {
        let Some(left) = self.rounds_left.checked_sub(1) else {
            self.outcome.masked = exhausted;
            return DrainAction::Stop;
        };
        self.rounds_left = left;
        action
    }
}

/// The state a channel carries once the stack has attached its frame region.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Attached {
    /// The ring geometry both sides agreed (the stack sized it from the
    /// device MTU); every [`FrameRings`] view binds with exactly this.
    geometry: RingGeometry,
    /// Sensitivity class the device honours when scrubbing its staging.
    class: BufferClass,
    /// Numeric IPC endpoint the driver `ipc_send`s a receive-frames notify
    /// to (the stack bound and owns it).
    notify_endpoint: u64,
    /// The stack instance that attached, the one whose calls drive the
    /// channel.
    stack: ProcId,
}

/// The driver-side handler of one NIC device channel.
///
/// Wraps the concrete [`Net`] device engine and tracks whether the stack has
/// attached a frame region. It never performs I/O: the process binary
/// receives the request, maps the region, and sends the reply this server
/// produces.
pub struct NetChannelServer<N: Net> {
    net: N,
    attached: Option<Attached>,
    /// Link state the last service reported, so the interrupt path can tell
    /// a change from a steady state.
    reported: LinkReport,
    /// The pre-filter count the last service reported.
    reported_filtered: u64,
    /// When the device's link is next to be looked at, once it has been asked
    /// for.
    look_due_ns: Option<u64>,
    /// The receive pre-filter the harvest path applies. Until the stack
    /// publishes an address set this admits everything, so nothing is ever
    /// dropped for want of a policy.
    filter: RxClassifier,
}

impl<N: Net> NetChannelServer<N> {
    /// Build a detached server over the device engine `net`.
    pub fn new(net: N) -> Self {
        Self {
            net,
            attached: None,
            // Until attach seeds it from the facts, assume the operational
            // default: a device that cannot sense its link reports `Up`.
            reported: LinkReport::default(),
            reported_filtered: 0,
            look_due_ns: None,
            filter: RxClassifier::new(RxFilterPolicy::admit_all()),
        }
    }

    /// Borrow the underlying device engine (host-test access).
    #[must_use]
    pub fn net(&self) -> &N {
        &self.net
    }

    /// Borrow the underlying device engine mutably.
    ///
    /// The driver process needs this to mask and unmask the device's
    /// completion sources and to acknowledge its interrupt around a drain —
    /// the interrupt-side work that is I/O and so lives in the serve loop
    /// rather than in this pure server.
    pub fn net_mut(&mut self) -> &mut N {
        &mut self.net
    }

    /// Whether the stack has attached a frame region.
    #[must_use]
    pub fn is_attached(&self) -> bool {
        self.attached.is_some()
    }

    /// The numeric IPC endpoint the driver notifies when receive frames
    /// arrive, or [`None`] while detached.
    #[must_use]
    pub fn notify_endpoint(&self) -> Option<u64> {
        self.attached.as_ref().map(|a| a.notify_endpoint)
    }

    /// The agreed ring geometry, or [`None`] while detached. The process
    /// binary sizes the region it maps from
    /// [`RingGeometry::region_len`](RingGeometry::region_len).
    #[must_use]
    pub fn geometry(&self) -> Option<RingGeometry> {
        self.attached.as_ref().map(|a| a.geometry)
    }

    /// Answer [`NetChannelRequest::Facts`](tairix_abi::driver::net_channel::NetChannelRequest::Facts):
    /// the device's validated facts, or a `-errno` status on a device fault.
    #[must_use]
    pub fn facts_reply(&self) -> [u8; NET_CHANNEL_FACTS_REPLY_LEN] {
        encode_facts_reply(
            self.net
                .device_facts()
                .map_err(tairix_abi::DriverError::as_errno),
        )
    }

    /// Answer [`NetChannelRequest::Attach`](tairix_abi::driver::net_channel::NetChannelRequest::Attach):
    /// from `stack`: validate the offered geometry against the device and, on
    /// success, move to attached by it. Returns the status frame. An attach
    /// replaces any before it, whose region the process has already given
    /// back, so a refused one leaves the server detached (fail closed — a
    /// rejected attach never half-binds).
    ///
    /// Both directions' slots must be able to carry the device's largest
    /// frame (its MTU plus the Ethernet header), and a transmit slot must
    /// not exceed the staging bound the driver reported through
    /// [`facts_reply`](Self::facts_reply): a ring smaller than the device
    /// needs, or a super-frame slot larger than the driver can stage, is
    /// refused rather than silently dropping oversize frames later.
    #[must_use]
    pub fn attach(&mut self, params: AttachParams, stack: ProcId) -> [u8; STATUS_REPLY_LEN] {
        let result = self.try_attach(params, stack);
        encode_status_reply(result)
    }

    fn try_attach(&mut self, params: AttachParams, stack: ProcId) -> Result<(), Errno> {
        self.attached = None;
        let facts = self
            .net
            .device_facts()
            .map_err(tairix_abi::DriverError::as_errno)?;
        // Checked against the driver's own facts, never against a
        // re-derivation of the stack's sizing: the floor is one device
        // frame each way and the transmit ceiling is this driver's staging
        // bound, so a geometry the driver could not serve is refused here
        // instead of dropping frames on the hot path.
        let frame = facts.frame_capacity()?;
        if params.geometry.rx_slot_capacity() < frame
            || params.geometry.tx_slot_capacity() < frame
            || params.geometry.tx_slot_capacity() > facts.max_tx_frame
        {
            return Err(Errno::OutOfRange);
        }
        self.attached = Some(Attached {
            geometry: params.geometry,
            class: params.class,
            notify_endpoint: params.notify_endpoint,
            stack,
        });
        // The stack reads the facts once attached, so a change from here on
        // is one it has not seen and must be told of.
        self.reported = facts.link_report();
        Ok(())
    }

    /// Whether `caller` may make `request`: the network stack alone, and once
    /// it has attached only the instance that attached, save to ask the
    /// facts or to attach in its place, as a restarted stack does.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for any other caller.
    pub fn admit(
        &self,
        request: &net_channel::NetChannelRequest,
        caller: &Origin,
    ) -> Result<(), Errno> {
        if !from_network_stack(caller) {
            return Err(Errno::PermissionDenied);
        }
        // The driver rings no mailbox but its caller's own.
        if let net_channel::NetChannelRequest::Attach(params) = request {
            if !net_channel::is_notify_endpoint_of(caller.pid(), params.notify_endpoint) {
                return Err(Errno::PermissionDenied);
            }
        }
        let opening = matches!(
            request,
            net_channel::NetChannelRequest::Facts | net_channel::NetChannelRequest::Attach(_)
        );
        match &self.attached {
            Some(attached) if !opening && attached.stack != caller.proc_id() => {
                Err(Errno::PermissionDenied)
            }
            _ => Ok(()),
        }
    }

    /// Answer [`NetChannelRequest::Service`](tairix_abi::driver::net_channel::NetChannelRequest::Service):
    /// bind the frame rings over the caller-mapped `region` and drive one
    /// [`Net::service`] doorbell, reporting what moved.
    ///
    /// `region` is the driver's own mapping of the shared frame region (the
    /// process binary `shm_map`ped the grant the stack forwarded in
    /// [`Attach`](tairix_abi::driver::net_channel::NetChannelRequest::Attach)).
    /// A service before attach fails closed with [`Errno::NotConnected`]; a
    /// region whose length does not match the agreed geometry, or a device
    /// fault, is the typed error carried in the reply.
    #[must_use]
    pub fn service_reply(&mut self, region: &mut [u8]) -> [u8; NET_CHANNEL_SERVICE_REPLY_LEN] {
        encode_service_reply(self.service(region))
    }

    /// Drive one device doorbell over `region` and return its report.
    ///
    /// The same work [`service_reply`](Self::service_reply) encodes, for the
    /// driver's own interrupt path: a device interrupt harvests straight
    /// into the shared region rather than waiting to be asked, so the report
    /// is needed as a value rather than as reply bytes.
    ///
    /// # Errors
    ///
    /// [`Errno::NotConnected`] before attach, [`Errno::BufferTooSmall`] or
    /// [`Errno::BadAlignment`] for a region that does not match the agreed
    /// geometry, or the device's typed fault.
    pub fn service(&mut self, region: &mut [u8]) -> Result<ServiceReport, Errno> {
        let attached = self.attached.as_ref().ok_or(Errno::NotConnected)?;
        let mut rings =
            FrameRings::bind(region, attached.geometry, attached.class)?.with_admit(&self.filter);
        let report = self
            .net
            .service(&mut rings)
            .map_err(tairix_abi::DriverError::as_errno)?;
        self.reported = report.link_report();
        self.reported_filtered = report.filtered;
        Ok(report)
    }

    /// The link the last [`service`](Self::service) reported, or attach
    /// found.
    ///
    /// Lets the driver's interrupt path tell a link *change* from a steady
    /// state, so a notify goes out for a cable pull on an interface with no
    /// traffic — the only thing that would otherwise surface it is an
    /// unrelated transmit.
    #[must_use]
    pub fn reported(&self) -> LinkReport {
        self.reported
    }

    /// Look at the link of a device whose interrupt does not tell of it, once it
    /// is time to by the clock `now_ns` reads. The clock is read for no other
    /// device.
    pub fn watch_link(&mut self, now_ns: impl FnOnce() -> u64) -> LinkWatch {
        let Some(every_ns) = self.net.link_look_ns() else {
            return LinkWatch {
                looked: false,
                wait_ns: NO_TIMEOUT_NS,
            };
        };
        let now_ns = now_ns();
        let due_ns = *self
            .look_due_ns
            .get_or_insert(now_ns.saturating_add(every_ns));
        if now_ns < due_ns {
            return LinkWatch {
                looked: false,
                wait_ns: due_ns - now_ns,
            };
        }
        // A fault has nowhere to be reported from here: the next service meets
        // it, and answers it.
        let _ = self.net.look_at_link();
        let wait_ns = self.net.link_look_ns().unwrap_or(every_ns);
        self.look_due_ns = Some(now_ns.saturating_add(wait_ns));
        LinkWatch {
            looked: true,
            wait_ns,
        }
    }

    /// Whether the device's facts state a link other than the one the stack
    /// last heard: a radio's control moves its port, and a [look at
    /// it](Self::watch_link) finds it moved, with no service to report it.
    #[must_use]
    pub fn link_moved(&self) -> bool {
        self.net
            .device_facts()
            .is_ok_and(|facts| facts.link_report() != self.reported)
    }

    /// The cumulative pre-filter count the last [`service`](Self::service)
    /// reported: what a notify held since is offered with.
    #[must_use]
    pub fn reported_filtered(&self) -> u64 {
        self.reported_filtered
    }

    /// Answer [`NetChannelRequest::SetRxFilter`](tairix_abi::driver::net_channel::NetChannelRequest::SetRxFilter):
    /// replace the local addresses the receive pre-filter matches against.
    ///
    /// Always accepted: the filter can only ever shed work, so there is
    /// nothing for a device to refuse and no state it could conflict with.
    /// Accepted whether or not the channel is attached, so the stack may
    /// publish an address set before frames flow.
    #[must_use]
    pub fn set_rx_filter_reply(&mut self, policy: RxFilterPolicy) -> [u8; STATUS_REPLY_LEN] {
        self.filter = RxClassifier::new(policy);
        encode_status_reply(Ok(()))
    }

    /// Answer [`NetChannelRequest::SetMulticast`](tairix_abi::driver::net_channel::NetChannelRequest::SetMulticast):
    /// replace the group addresses the device admits.
    ///
    /// Accepted whether or not the channel is attached: the filter is device
    /// state, not channel state, so the stack may program it before frames
    /// flow. A device that does not filter groups refuses with
    /// [`Errno::NotImplemented`]; an over-large set is refused whole and the
    /// previously admitted set stays in force.
    #[must_use]
    pub fn set_multicast_reply(&mut self, groups: &McastGroups) -> [u8; STATUS_REPLY_LEN] {
        encode_status_reply(
            self.net
                .set_multicast_groups(groups.as_slice())
                .map_err(tairix_abi::DriverError::as_errno),
        )
    }

    /// Answer [`NetChannelRequest::Detach`](tairix_abi::driver::net_channel::NetChannelRequest::Detach):
    /// forget the attach state. The process binary unmaps the region and
    /// forgets the notify port; the device itself stays live for a later
    /// re-attach.
    #[must_use]
    pub fn detach(&mut self) -> [u8; STATUS_REPLY_LEN] {
        self.attached = None;
        encode_status_reply(Ok(()))
    }
}

#[cfg(test)]
mod tests;
