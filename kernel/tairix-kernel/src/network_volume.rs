//! Network volumes (`plans/FSSERVE.md` §6): what a network filesystem server
//! offers the kernel for one principal, that principal's attach of it, and its
//! retirement by its owner, by its server, or with its server.
//!
//! An offer holds the server's channel and mounts nothing. Its attach mounts
//! the server's lanes, uncached, at `/Storage/<name>` under the presentation
//! the principal may ask for, and binds it at an explicit target in the same
//! call. The volume's identity is derived here from the server's attested
//! application, the principal and the offer's key, so a server never names
//! another's volume, or a local one.
//!
//! A volume its server retires — withdrawn or lost — leaves the namespace at
//! once, unless the server last said it held writes it had not published:
//! that one stays, its stand-in answering a device fault and the mount
//! reporting the loss, until its owner detaches it. However a volume leaves,
//! what lies on it leaves with it ([`Departed`]). The registry is a spin
//! lock, and a retirement never waits on the server's own lanes, so a server
//! that cannot answer cannot hold up its own retirement.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::driver::filesystem::MountFlags;
use tairix_abi::fsserve::{Lanes, ServeOffer};
use tairix_abi::netattach::{
    AttachReply, FsserveCtl, NetworkAttach, NetworkAttachReply, NetworkOffer, OfferId,
    OFFERS_PER_PROCESS, OFFER_KEY_LEN, OFFER_LABEL_MAX,
};
use tairix_abi::origin::ProcId;
use tairix_abi::sysinfo::{MountAvailability, MountOwner};
use tairix_abi::volume::{FormatName, ViewBindRequest, VolumeDetachRequest, VOLUME_NAME_MAX};
use tairix_abi::{AppIdentity, DriverHandle, Errno};
use tairix_crypto::Sha256Stream;
use tairix_fsprobe::name::{chosen, NameBase};
use tairix_inline::{ArrayString, ArrayVec};
use tairix_kernel_core::fs::served::{ServedFs, ServedState, ServerActivity};
use tairix_kernel_core::fs::{OfferingServer, Principal, RegisterError, ServeChannel};
use tairix_kernel_core::sharedreg::KernelHold;
use tairix_kernel_core::{Attachment, BindsWithin, FilesystemService, VfsError};
use tairix_kernel_ipc::{CallEndpoint, EndpointId};
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};
use tairix_sync::SpinLock;
use tairix_util::fallible::concatenated;

use super::{
    mount_flags, publish_and_register, record, record_retired, refusal_level, show_named,
    storage_path, take_down, Naming, Refused, Wiring, Writes,
};
use crate::kernel_fs::KernelFs;
use crate::system_mount::{FS_SERVICE, LATE_FILESYSTEM, VOLUME_FOREST};
use crate::volume_policy::{presentation_word, Presented, PresentedFs};

/// Audit event: a server offered a network volume to a principal.
const NETWORK_VOLUME_OFFERED: EventId = EventId(4300);
/// Audit event: a principal attached a network volume offered to it.
const NETWORK_VOLUME_ATTACHED: EventId = EventId(4301);
/// Audit event: a network volume's attach was refused.
const NETWORK_ATTACH_REFUSED: EventId = EventId(4302);
/// Audit event: a network volume was detached by its owner or the mount
/// authority.
const NETWORK_VOLUME_DETACHED: EventId = EventId(4303);
/// Audit event: a network volume's detach was refused.
const NETWORK_DETACH_REFUSED: EventId = EventId(4304);
/// Audit event: a server withdrew its offer or its volume, or was lost.
const NETWORK_VOLUME_RETIRED: EventId = EventId(4305);

/// Where network volumes' mount handles are numbered from: disjoint from the
/// runtime and the boot volumes' handles.
const NETWORK_HANDLE_BASE: u64 = 0x4E45_5400_0000_0000;

/// The domain-separation label of a network volume's identity.
const IDENTITY_CONTEXT: &[u8] = b"tairix-network-volume/v1";

/// The network volumes offered and attached.
pub(super) struct NetworkVolumes {
    /// In ascending offer order.
    volumes: SpinLock<Vec<NetworkVolume>>,
    next_handle: AtomicU64,
}

/// One network volume.
struct NetworkVolume {
    offer: OfferId,
    /// The process that offered it, which alone speaks for it.
    server: u64,
    /// The endpoint it is served over.
    endpoint: u64,
    /// The principal it was offered to.
    for_uid: u32,
    /// The one process of it that may attach it.
    for_process: ProcId,
    volume_id: [u8; 16],
    /// What the mount table shows it came from, whole: the table cuts it.
    source: Arc<String>,
    serve: ServeOffer,
    lanes: Lanes,
    activity: Arc<ServerActivity>,
    /// What its server reports of it, from the offer on, so a standing
    /// reported before the attach is listed from the attach.
    served: Arc<ServedState>,
    stage: Stage,
    /// An attach or detach holds it: nothing else acts on it until that ends.
    claimed: bool,
    /// Its server withdrew it or was lost while it was claimed; the claim's
    /// holder retires it as it lets go, still holding it.
    retiring: bool,
    /// Its server abandoned it while an attach held it: retired as that
    /// attach lets go, unless the attach took it.
    abandoning: bool,
}

/// Where a network volume stands.
enum Stage {
    /// Offered, its channel held for the attach.
    Offered {
        endpoint: Arc<CallEndpoint>,
        window: Arc<KernelHold>,
        /// What the volume calls itself, which an attach naming no name
        /// names it from.
        label: ArrayString<OFFER_LABEL_MAX>,
    },
    /// Attached.
    Attached(Attached),
    /// Its server left with writes unpublished; its stand-in answers until its
    /// owner detaches it.
    Lost(Attached),
}

/// What an attached network volume is in the namespace.
#[derive(Clone, Copy)]
struct Attached {
    handle: DriverHandle,
    name: ArrayString<VOLUME_NAME_MAX>,
    owner: u32,
}

/// The facts of an offer an attach builds on, read out of the registry.
struct Claimed {
    endpoint: Arc<CallEndpoint>,
    window: Arc<KernelHold>,
    volume_id: [u8; 16],
    source: Arc<String>,
    label: ArrayString<OFFER_LABEL_MAX>,
    serve: ServeOffer,
    lanes: Lanes,
    activity: Arc<ServerActivity>,
    served: Arc<ServedState>,
}

/// Who attaches an offer: the principal, and the one process of it the offer
/// names.
#[derive(Clone, Copy)]
pub(super) struct Attacher<'a> {
    pub(super) caller: &'a Principal<'a>,
    pub(super) process: ProcId,
}

/// An operation's hold on one network volume, let go on drop: one its server
/// retired while it was held is retired then, and `departed` told.
struct Claim<'a> {
    volumes: &'a NetworkVolumes,
    offer: OfferId,
    audit: &'static (dyn Sink + Sync),
    departed: Departed<'a>,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let cause = {
            let mut volumes = self.volumes.volumes.lock();
            let Some(at) = position(&volumes, self.offer) else {
                return;
            };
            let volume = &mut volumes[at];
            let abandoned = core::mem::take(&mut volume.abandoning) && volume.offered();
            if core::mem::take(&mut volume.retiring) {
                "retired_while_held"
            } else if abandoned {
                "abandoned"
            } else {
                volume.claimed = false;
                return;
            }
        };
        self.volumes
            .retire_claimed(self.offer, self.audit, cause, self.departed);
    }
}

impl NetworkVolumes {
    /// An empty registry.
    pub(super) const fn new() -> Self {
        Self {
            volumes: SpinLock::new(Vec::new()),
            next_handle: AtomicU64::new(NETWORK_HANDLE_BASE + 1),
        }
    }

    /// Hold the volume `server` offers as `id` over `channel`, for a process
    /// the caller has proven live and the principal's.
    ///
    /// # Errors
    ///
    /// [`Errno::AlreadyExists`] for a volume of the same identity offered,
    /// attached or published already; [`Errno::LimitExceeded`] for a process
    /// with [`OFFERS_PER_PROCESS`] offers from `server` it has not attached;
    /// [`Errno::OutOfMemory`].
    pub(super) fn offer(
        &self,
        wiring: &Wiring,
        server: &OfferingServer<'_>,
        offer: &NetworkOffer<'_>,
        id: OfferId,
        channel: ServeChannel,
    ) -> Result<(), Errno> {
        let volume_id = identity(server.app, offer.for_uid, &offer.key);
        let window = Arc::try_new(channel.window).map_err(|_| Errno::OutOfMemory)?;
        let activity = Arc::try_new(ServerActivity::default()).map_err(|_| Errno::OutOfMemory)?;
        let state = Arc::try_new(ServedState::unlisted()).map_err(|_| Errno::OutOfMemory)?;
        let source = concatenated(&[offer.source]).ok_or(Errno::OutOfMemory)?;
        let volume = NetworkVolume {
            offer: id,
            server: server.process,
            endpoint: channel.endpoint.id().0,
            for_uid: offer.for_uid,
            for_process: offer.for_process,
            volume_id,
            source: Arc::try_new(source).map_err(|_| Errno::OutOfMemory)?,
            serve: offer.serve,
            lanes: offer.lanes,
            activity,
            served: state,
            stage: Stage::Offered {
                endpoint: channel.endpoint,
                window,
                label: ArrayString::try_from(offer.label).map_err(|_| Errno::OutOfRange)?,
            },
            claimed: false,
            retiring: false,
            abandoning: false,
        };
        {
            let mut volumes = self.volumes.lock();
            // One pass: the identity taken, and what this server already
            // offers this process unattached — one server cannot fill
            // another's room.
            let mut pending = 0;
            for held in volumes.iter() {
                if held.volume_id == volume_id {
                    return Err(Errno::AlreadyExists);
                }
                if held.server == server.process
                    && held.for_process == offer.for_process
                    && held.offered()
                {
                    pending += 1;
                }
            }
            if pending >= OFFERS_PER_PROCESS {
                return Err(Errno::LimitExceeded);
            }
            volumes.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
            let at = volumes.partition_point(|v| v.offer < id);
            volumes.insert(at, volume);
        }
        log(
            wiring.audit,
            &Event {
                level: Level::Info,
                id: NETWORK_VOLUME_OFFERED,
                message: "network-volume: a server offered a volume",
                fields: &[
                    Field {
                        key: "source",
                        value: FieldValue::Str(offer.source),
                    },
                    Field {
                        key: "uid",
                        value: FieldValue::UnsignedInt(u64::from(offer.for_uid)),
                    },
                ],
            },
        );
        Ok(())
    }

    /// The process `process` ended: every offer waiting unattached for it is
    /// retired, and one an attach holds is retired as that attach lets go.
    pub(super) fn process_ended(&self, wiring: &Wiring, process: ProcId) {
        loop {
            let mut ended = ArrayVec::<OfferId, OFFERS_PER_PROCESS>::new();
            {
                let mut volumes = self.volumes.lock();
                for volume in volumes
                    .iter_mut()
                    .filter(|v| v.for_process == process && v.offered() && !v.abandoning)
                {
                    if volume.claimed {
                        volume.abandoning = true;
                    } else if ended.try_push(volume.offer).is_ok() {
                        volume.claimed = true;
                    } else {
                        break;
                    }
                }
            }
            if ended.is_empty() {
                return;
            }
            for offer in ended {
                self.retire_claimed(offer, wiring.audit, "abandoned", &|_| {});
            }
        }
    }

    /// `op` on the volume `server` offered as `offer`, telling `departed` of
    /// an attached volume a withdrawal retired.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for no such offer of `server`'s; [`Errno::Busy`]
    /// for an abandon of one attached or lost, or held by an attach — which
    /// retires it as it lets go, unless it took it.
    pub(super) fn ctl(
        &self,
        wiring: &Wiring,
        server: u64,
        offer: OfferId,
        op: FsserveCtl,
        departed: Departed<'_>,
    ) -> Result<(), Errno> {
        let cause = {
            let mut volumes = self.volumes.lock();
            let at = position(&volumes, offer)
                .filter(|&at| volumes[at].server == server)
                .ok_or(Errno::NotFound)?;
            let volume = &mut volumes[at];
            let cause = match op {
                FsserveCtl::Alive => {
                    volume.activity.touch();
                    return Ok(());
                }
                FsserveCtl::Standing(standing) => {
                    volume.served.set_standing(standing);
                    return Ok(());
                }
                FsserveCtl::Withdraw if volume.claimed => {
                    volume.retiring = true;
                    return Ok(());
                }
                FsserveCtl::Withdraw => "withdrawn",
                FsserveCtl::Abandon if !volume.offered() => {
                    return Err(Errno::Busy);
                }
                FsserveCtl::Abandon if volume.claimed => {
                    volume.abandoning = true;
                    return Err(Errno::Busy);
                }
                FsserveCtl::Abandon => "abandoned",
            };
            volume.claimed = true;
            cause
        };
        self.retire_claimed(offer, wiring.audit, cause, departed);
        Ok(())
    }

    /// Whether the volume published as `volume_id` is a network volume.
    pub(super) fn holds(&self, volume_id: &[u8; 16]) -> bool {
        self.volumes
            .lock()
            .iter()
            .any(|v| v.volume_id == *volume_id)
    }

    /// The server serving over `endpoint` is gone: retire each volume it
    /// offered, telling `departed` of each that leaves the namespace or stays
    /// lost. Takes no sleeping lock.
    pub(super) fn server_lost(
        &self,
        endpoint: u64,
        audit: &'static (dyn Sink + Sync),
        departed: Departed<'_>,
    ) {
        // In offer order, each search resuming past the last one handled.
        let mut after = None;
        loop {
            let offer = {
                let mut volumes = self.volumes.lock();
                let from = after.map_or(0, |last| volumes.partition_point(|v| v.offer <= last));
                // A lost one has been retired already: its owner's detach is
                // what remains of it.
                let Some(volume) = volumes[from..].iter_mut().find(|v| {
                    v.endpoint == endpoint && !v.retiring && !matches!(v.stage, Stage::Lost(_))
                }) else {
                    return;
                };
                after = Some(volume.offer);
                if volume.claimed {
                    volume.retiring = true;
                    continue;
                }
                volume.claimed = true;
                volume.offer
            };
            self.retire_claimed(offer, audit, "server_lost", departed);
        }
    }

    /// Attach the volume offered as `offer` for `by`, as `attach` asks.
    /// One whose name or target is refused leaves again, `held` settling what
    /// was held on it meanwhile, and its offer stays.
    ///
    /// # Errors
    ///
    /// As [`tairix_kernel_core::VolumeService::attach_offered`].
    pub(super) fn attach(
        &self,
        wiring: &Wiring,
        by: Attacher<'_>,
        offer: OfferId,
        attach: &NetworkAttach<'_>,
        name_reserved: &dyn Fn(&str) -> bool,
        held: HeldOn<'_>,
    ) -> Result<NetworkAttachReply, Errno> {
        let audit = wiring.audit;
        let caller = by.caller;
        let (claim, offered) = self.claim_offer(offer, by, audit, held.departed)?;
        let subject = attach.name.unwrap_or(offered.source.as_str());
        let refused = |cause: &'static str, errno: Errno| {
            record(
                audit,
                Level::Warn,
                NETWORK_ATTACH_REFUSED,
                ATTACH_REFUSED,
                subject,
                cause,
            );
            errno
        };
        let presented = Presented::asked_by(caller, attach.presentation)
            .map_err(|errno| refused("presentation_refused", errno))?;
        if attach.name.is_some_and(|name| !chosen(name.as_bytes())) {
            return Ok(NetworkAttachReply::NameRefused(refused(
                "name_reserved",
                Errno::OutOfRange,
            )));
        }
        let read_only = attach.read_only || offered.serve.write_refusal.is_some();
        let handle = self.mint_handle()?;
        let lanes = Self::lanes(&offered, presented, audit)
            .map_err(|errno| refused("lanes_unbuilt", errno))?;
        let naming = Naming {
            asked: attach.name,
            base: NameBase::served(offered.label.as_bytes(), offered.source.as_bytes()),
            identity: offered.volume_id,
        };
        let name = match Self::mount(handle, read_only, presented, naming, name_reserved) {
            Ok(name) => name,
            // A naming outcome whether a name was asked or the policy's are
            // all taken: nothing attached, the offer left to attach again.
            Err(Refused::NameInUse) => {
                let (cause, errno) = Refused::NameInUse.parts();
                return Ok(NetworkAttachReply::NameRefused(refused(cause, errno)));
            }
            Err(unshown) => {
                let (cause, errno) = unshown.parts();
                return Err(refused(cause, errno));
            }
        };
        let shown = Shown {
            handle,
            name: &name,
            read_only,
            owner: presented.owner(caller.uid),
        };
        // Listed before it is registered, so no move of its standing falls
        // between the table showing it and its followers being told.
        offered.served.list();
        let reply = Self::register(&shown, lanes, &offered, audit)
            .map_err(|(cause, errno)| refused(cause, errno))?;
        let attached = Attached {
            handle,
            name,
            owner: caller.uid,
        };
        if let Some(target) = attach.target {
            let bind = ViewBindRequest {
                volume_id: offered.volume_id,
                subtree: "/",
                target,
                narrowing: MountFlags::default(),
            };
            if let Err(errno) = FS_SERVICE.view_bind(caller.uid, caller.caps, &bind) {
                // Reachable from the moment it was registered, so an image
                // attached on it meanwhile is detached first, and what anyone
                // left held on the server is let go with it.
                let _ = (held.settle)(attached.handle, true);
                if take_down(attached.handle, offered.volume_id, true, Writes::Served).is_ok() {
                    (held.departed)(attached.handle);
                }
                return Ok(NetworkAttachReply::TargetRefused(refused(
                    "target_refused",
                    errno,
                )));
            }
        }
        record(
            audit,
            Level::Info,
            NETWORK_VOLUME_ATTACHED,
            "network-volume: attached for its principal",
            &attached.name,
            presentation_word(attach.presentation),
        );
        {
            let mut volumes = self.volumes.lock();
            if let Some(at) = position(&volumes, offer) {
                volumes[at].stage = Stage::Attached(attached);
            }
        }
        drop(claim);
        Ok(NetworkAttachReply::Attached(reply))
    }

    /// Detach the network volume `request` names, for `caller`, once `held`
    /// has settled what is held on it, telling it once the volume has left:
    /// what entered on it as it was detached leaves with it.
    ///
    /// # Errors
    ///
    /// As [`tairix_kernel_core::VolumeService::detach`].
    pub(super) fn detach(
        &self,
        wiring: &Wiring,
        request: &VolumeDetachRequest,
        caller: &Principal<'_>,
        held: HeldOn<'_>,
    ) -> Result<(), Errno> {
        let audit = wiring.audit;
        let departed = held.departed;
        let (claim, attached, lost, endpoint) = {
            let mut volumes = self.volumes.lock();
            let volume = volumes
                .iter_mut()
                .find(|v| v.volume_id == request.volume_id)
                .ok_or(Errno::NotFound)?;
            let (attached, lost) = match volume.stage {
                Stage::Attached(attached) => (attached, false),
                Stage::Lost(attached) => (attached, true),
                Stage::Offered { .. } => return Err(Errno::NotFound),
            };
            if attached.owner != caller.uid && !caller.may_mount() {
                drop(volumes);
                record(
                    audit,
                    Level::Warn,
                    NETWORK_DETACH_REFUSED,
                    DETACH_REFUSED,
                    &attached.name,
                    "not_owner",
                );
                return Err(Errno::PermissionDenied);
            }
            if volume.claimed {
                return Err(Errno::Busy);
            }
            volume.claimed = true;
            let claim = Claim {
                volumes: self,
                offer: volume.offer,
                audit,
                departed,
            };
            (claim, attached, lost, volume.endpoint)
        };
        let force = request.mode.forces(lost);
        let given_up = match (held.settle)(attached.handle, force).and_then(|()| {
            let writes = if lost { Writes::Lost } else { Writes::Served };
            take_down(attached.handle, request.volume_id, force, writes)
        }) {
            Ok(given_up) => given_up,
            Err((cause, errno)) => {
                record(
                    audit,
                    refusal_level(request.mode, errno),
                    NETWORK_DETACH_REFUSED,
                    DETACH_REFUSED,
                    &attached.name,
                    cause,
                );
                return Err(errno);
            }
        };
        {
            let mut volumes = self.volumes.lock();
            if let Some(at) = volumes
                .iter()
                .position(|v| v.volume_id == request.volume_id)
            {
                volumes.remove(at);
            }
        }
        drop(claim);
        departed(attached.handle);
        end_endpoint(endpoint, audit);
        record(
            audit,
            if force { Level::Warn } else { Level::Info },
            NETWORK_VOLUME_DETACHED,
            "network-volume: detached",
            &attached.name,
            if given_up.unflushed {
                "forced_unflushed"
            } else if force {
                "forced"
            } else {
                "clean"
            },
        );
        Ok(())
    }

    /// Retire the volume offered as `offer`, which the caller has claimed,
    /// for `cause`, and let the claim go: an offer goes with its channel; an
    /// attached volume leaves the namespace, or stays lost while its server
    /// held writes it had not published, and `departed` is told once the
    /// registry lock is let go. Takes no sleeping lock.
    fn retire_claimed(
        &self,
        offer: OfferId,
        audit: &'static (dyn Sink + Sync),
        cause: &str,
        departed: Departed<'_>,
    ) {
        let retiring = {
            let mut volumes = self.volumes.lock();
            let Some(at) = position(&volumes, offer) else {
                return;
            };
            let volume = &mut volumes[at];
            match volume.stage {
                Stage::Attached(attached) => Retiring {
                    attached,
                    volume_id: volume.volume_id,
                    source: Arc::clone(&volume.source),
                    format: volume.serve.format,
                    endpoint: volume.endpoint,
                },
                // Retired already; its owner's detach is what remains.
                Stage::Lost(_) => {
                    volume.claimed = false;
                    volume.retiring = false;
                    return;
                }
                Stage::Offered { .. } => {
                    let dropped = volumes.remove(at);
                    drop(volumes);
                    record_retired(
                        audit,
                        NETWORK_VOLUME_RETIRED,
                        RETIRED,
                        &dropped.source,
                        cause,
                        "offer_dropped",
                    );
                    end_endpoint(dropped.endpoint, audit);
                    return;
                }
            }
        };
        let handle = retiring.attached.handle;
        let lost = LATE_FILESYSTEM.holds_unpublished(handle);
        if lost {
            retiring.stand_in();
        } else {
            if let Ok(vfs) = LATE_FILESYSTEM.vfs() {
                let _ = vfs.mounts_write().detach(handle, BindsWithin::Withdraw);
            }
            let _ = LATE_FILESYSTEM.unregister(handle);
            let _ = VOLUME_FOREST.unpublish(&retiring.volume_id);
        }
        {
            let mut volumes = self.volumes.lock();
            if let Some(at) = position(&volumes, offer) {
                if lost {
                    let volume = &mut volumes[at];
                    volume.stage = Stage::Lost(retiring.attached);
                    volume.claimed = false;
                    volume.retiring = false;
                } else {
                    volumes.remove(at);
                }
            }
        }
        record_retired(
            audit,
            NETWORK_VOLUME_RETIRED,
            RETIRED,
            &retiring.attached.name,
            cause,
            if lost {
                "unpublished_writes_lost"
            } else {
                "retracted"
            },
        );
        end_endpoint(retiring.endpoint, audit);
        departed(handle);
    }

    /// Claim the offer `offer` made to `by`.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for no offer made to that program under that id, and
    /// [`Errno::AlreadyExists`] for one attached already; [`Errno::Busy`] for
    /// one another operation holds.
    fn claim_offer<'a>(
        &'a self,
        offer: OfferId,
        by: Attacher<'_>,
        audit: &'static (dyn Sink + Sync),
        departed: Departed<'a>,
    ) -> Result<(Claim<'a>, Claimed), Errno> {
        let mut volumes = self.volumes.lock();
        let ours = |volume: &NetworkVolume| {
            volume.for_uid == by.caller.uid && volume.for_process == by.process
        };
        let at = position(&volumes, offer)
            .filter(|&at| ours(&volumes[at]))
            .ok_or(Errno::NotFound)?;
        let volume = &mut volumes[at];
        let Stage::Offered {
            endpoint,
            window,
            label,
        } = &volume.stage
        else {
            return Err(Errno::AlreadyExists);
        };
        if volume.claimed {
            return Err(Errno::Busy);
        }
        let claimed = Claimed {
            endpoint: Arc::clone(endpoint),
            window: Arc::clone(window),
            volume_id: volume.volume_id,
            source: Arc::clone(&volume.source),
            label: *label,
            serve: volume.serve,
            lanes: volume.lanes,
            activity: Arc::clone(&volume.activity),
            served: Arc::clone(&volume.served),
        };
        volume.claimed = true;
        Ok((
            Claim {
                volumes: self,
                offer,
                audit,
                departed,
            },
            claimed,
        ))
    }

    /// A mount handle no volume has held this boot.
    fn mint_handle(&self) -> Result<DriverHandle, Errno> {
        let serial = self.next_handle.fetch_add(1, Ordering::Relaxed);
        DriverHandle::from_raw(serial).map_err(|_| Errno::NoSpace)
    }

    /// The lanes `offered` is served by, each presented as `presented` says.
    fn lanes(
        offered: &Claimed,
        presented: Presented,
        audit: &'static (dyn Sink + Sync),
    ) -> Result<Vec<Box<dyn KernelFs>>, Errno> {
        let built = ServedFs::lanes(
            &offered.endpoint,
            &offered.window,
            offered.lanes,
            offered.serve,
            &offered.activity,
            &offered.served,
            audit,
        )?;
        let mut drivers: Vec<Box<dyn KernelFs>> = Vec::new();
        drivers
            .try_reserve_exact(built.len())
            .map_err(|_| Errno::OutOfMemory)?;
        for fs in built {
            let lane =
                Box::try_new(PresentedFs::whole(fs, presented)).map_err(|_| Errno::OutOfMemory)?;
            drivers.push(lane);
        }
        Ok(drivers)
    }

    /// Make the volume `shown` mounted reachable: its reply, its identity
    /// published and its lanes registered for its owner, the mount taken back
    /// out if any of it is refused.
    ///
    /// # Errors
    ///
    /// The cause and errno of the step refused.
    fn register(
        shown: &Shown<'_>,
        lanes: Vec<Box<dyn KernelFs>>,
        offered: &Claimed,
        audit: &'static (dyn Sink + Sync),
    ) -> Result<AttachReply, (&'static str, Errno)> {
        let unmount = || {
            if let Ok(vfs) = LATE_FILESYSTEM.vfs() {
                let _ = vfs
                    .mounts_write()
                    .detach(shown.handle, BindsWithin::Withdraw);
            }
        };
        let reply =
            AttachReply::new(offered.volume_id, shown.name, shown.read_only).map_err(|errno| {
                unmount();
                ("name_unrepliable", errno)
            })?;
        publish_and_register(offered.volume_id, shown.name, audit, unmount, || {
            LATE_FILESYSTEM
                .register_network(
                    shown.handle,
                    lanes,
                    &offered.source,
                    offered.serve.format.as_str(),
                    offered.volume_id,
                    Some(shown.owner),
                )
                .map(drop)
                .map_err(RegisterError::refusal)
        })?;
        let _ = LATE_FILESYSTEM.set_served_state(shown.handle, Some(Arc::clone(&offered.served)));
        Ok(reply)
    }

    /// Show the volume `handle` serves in the catalog under the name
    /// `naming` gives it.
    ///
    /// # Errors
    ///
    /// [`Refused::NameInUse`] for the name asked for, or every name the policy
    /// gives, taken; the mount table's refusals.
    fn mount(
        handle: DriverHandle,
        read_only: bool,
        presented: Presented,
        naming: Naming<'_>,
        name_reserved: &dyn Fn(&str) -> bool,
    ) -> Result<ArrayString<VOLUME_NAME_MAX>, Refused> {
        let vfs = LATE_FILESYSTEM
            .vfs()
            .map_err(|errno| Refused::Because("name_unavailable", errno))?;
        show_named(naming, |name| {
            if name_reserved(name) {
                return Ok(false);
            }
            let attachment = Attachment::new(handle, None, mount_flags(read_only));
            match vfs.mounts_write().attach_at(
                attachment,
                storage_path(name)?,
                presented.template(),
            ) {
                Ok(()) => Ok(true),
                Err(VfsError::AlreadyExists) => Ok(false),
                Err(err) => Err(("name_unavailable", err.to_errno())),
            }
        })
    }
}

/// A network volume mounted in the catalog, not yet registered.
struct Shown<'a> {
    handle: DriverHandle,
    name: &'a str,
    read_only: bool,
    owner: MountOwner,
}

#[cfg(test)]
impl NetworkVolumes {
    /// Run `during` while the network volume offered as `offer` is held as an
    /// attach or detach holds it, then let it go, telling `departed` if it was
    /// retired meanwhile.
    pub(super) fn while_held<T>(
        &self,
        offer: OfferId,
        audit: &'static (dyn Sink + Sync),
        departed: Departed<'_>,
        during: impl FnOnce() -> T,
    ) -> T {
        let held = {
            let mut volumes = self.volumes.lock();
            let free = position(&volumes, offer).filter(|&at| !volumes[at].claimed);
            free.map(|at| {
                volumes[at].claimed = true;
                Claim {
                    volumes: self,
                    offer,
                    audit,
                    departed,
                }
            })
        };
        assert!(held.is_some(), "a network volume nothing holds");
        let outcome = during();
        drop(held);
        outcome
    }
}

/// What the volumes held on a network volume need as it leaves.
#[derive(Clone, Copy)]
pub(super) struct HeldOn<'a> {
    /// Settles them before the volume, registered as the handle, is
    /// detached, forced or not: `(cause, errno)` for what keeps it.
    pub(super) settle: &'a dyn Fn(DriverHandle, bool) -> Result<(), (&'static str, Errno)>,
    /// Retires them once it has left.
    pub(super) departed: Departed<'a>,
}

/// What retires the volumes held on a network volume that has left the
/// namespace or stands in lost, told the handle it was registered as,
/// whichever path it left by. Called with no registry lock held.
pub(super) type Departed<'a> = &'a dyn Fn(DriverHandle);

impl NetworkVolume {
    /// Offered and not yet attached.
    const fn offered(&self) -> bool {
        matches!(self.stage, Stage::Offered { .. })
    }
}

/// Where offer `offer` sits in `volumes`.
fn position(volumes: &[NetworkVolume], offer: OfferId) -> Option<usize> {
    volumes.binary_search_by_key(&offer, |v| v.offer).ok()
}

/// The identity of the volume the application `app` serves `uid` under
/// `key`.
fn identity(app: &AppIdentity, uid: u32, key: &[u8; OFFER_KEY_LEN]) -> [u8; 16] {
    let bundle = app.bundle_id().as_bytes();
    let mut hash = Sha256Stream::new();
    hash.update(IDENTITY_CONTEXT);
    hash.update(app.publisher().as_bytes());
    hash.update(
        &u64::try_from(bundle.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    hash.update(bundle);
    hash.update(&uid.to_le_bytes());
    hash.update(key);
    let digest = hash.finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

/// An attached network volume its retirement acts on, read out of the
/// registry under the retirement's claim.
struct Retiring {
    attached: Attached,
    volume_id: [u8; 16],
    source: Arc<String>,
    format: FormatName,
    endpoint: u64,
}

impl Retiring {
    /// Put the fail-closed stand-in in the place of its lanes, under its
    /// registration, and report it lost. Parks on nothing.
    fn stand_in(&self) {
        super::RuntimeVolumeService::stand_in(
            self.attached.handle,
            (self.source.as_str(), self.format, self.volume_id),
            MountAvailability::UnavailableLost,
        );
    }
}

/// Take the served endpoint `endpoint` down, if it is still up: its server
/// learns its volume is gone by the endpoint going.
fn end_endpoint(endpoint: u64, audit: &'static (dyn Sink + Sync)) {
    tairix_kernel_core::callreg::take_down(EndpointId(endpoint), audit);
}

/// The message of a refused attach.
const ATTACH_REFUSED: &str = "network-volume: attach refused";

/// The message of a refused detach.
const DETACH_REFUSED: &str = "network-volume: detach refused";

/// The message of a retirement.
const RETIRED: &str = "network-volume: its server retired it";

#[cfg(test)]
#[path = "network_volume_tests.rs"]
mod tests;
