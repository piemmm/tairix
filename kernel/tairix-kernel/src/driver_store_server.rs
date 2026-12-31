//! The kernel-resident `/System` driver-store IPC **server**
//! (Design D D2b-2c — `plans/PI.md`).
//!
//! The disk-owning driver-store kthread (`crate::shared_block::DriverStoreService`)
//! keeps the read-only signed-bundle `/System` volume mounted for the life
//! of the system. The reactive user-space
//! device manager (`userland/system/devmgr`) reaches that volume through a
//! single capability-gated synchronous IPC call endpoint — the
//! [`tairix_abi::SyscallNumber::IPC_CALL`] surface served by a
//! [`tairix_kernel_ipc::CallEndpoint`] this server drains.
//!
//! This module is the arch-neutral half of that server: it owns no device
//! and no scheduling, only the request→reply translation. [`build_reply`]
//! decodes one [`tairix_abi::driver_store::StoreRequest`] and serves it
//! against a [`SystemFileService`]: a
//! [`StoreRequest::Catalogue`] scans the signed store and frames one opaque
//! `bundle_id` + decoded bind keys per bundle, while a
//! [`StoreRequest::Load`] runs
//! the signed gate and spawns the matched driver with only its node's
//! grants. The answer is framed with the shared
//! [`tairix_abi::driver_store`] wire encoders. [`serve_pending`] glues that
//! to the endpoint: drain one received call, build its reply, reply, and
//! wake the parked caller. The per-arch kthread loop
//! (`crate::aarch64::root_unlock`) calls [`serve_pending`] between parks.
//!
//! # Fail closed
//!
//! Every refusal — a malformed request, a read outside the store, a reply
//! that will not fit the endpoint's bound — is delivered **in band** as a
//! status-framed error reply, never a truncated
//! payload and never a panic. The server adds no authority of its own:
//! every capability and check stays in `kernel/core` behind the
//! [`SystemFileService`] delegation.

use core::cell::RefCell;
use core::convert::Infallible;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::{FilesystemRead, FilesystemSecurity};
use tairix_abi::driver::firmware::{
    self, FirmwareRead, DRIVER_FIRMWARE_ENDPOINT, FIRMWARE_MAX_REPLY, FIRMWARE_MAX_REQUEST,
};
use tairix_abi::driver_store::{
    self, is_first_folder, CatalogueItem, StoreRequest, DRIVER_STORE_ENDPOINT, MAX_REQUEST_LEN,
};
use tairix_abi::hwtree::HwResource;
use tairix_abi::Errno;
use tairix_caps::CapabilitySet;
use tairix_crypto::Ed25519PublicKey;
use tairix_devmgr::DriverLoader;
use tairix_drvhost::store::DriverStore;
use tairix_kernel_core::{
    AppStore, CooperativeYield, FirstRead, HwDriverTree, StoreWalk, SYSTEM_VOLUME_STORE_PATH,
};
use tairix_kernel_ipc::{CallEndpoint, CallEndpointLimits, EndpointId, RecvCall};
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_log::{Field, FieldValue, Sink};

use crate::app_store::APP_STORE;
use crate::driver_spawn_loader::{DriverProcessSpawn, SpawnDriverLoader};
use crate::hwtree_store::HwTreeStore;
use crate::root_mount::RootVolume;
use crate::system_files::SystemFileService;

/// Maximum request payload the driver-store endpoint accepts: the longest
/// of every request encoding (a [`StoreRequest::Catalogue`] is one opcode
/// byte; a [`StoreRequest::Load`] and a [`StoreRequest::Unload`] are each
/// nine) — a validation bound, not a scaling capacity.
///
/// Derived from the shared protocol bound so the server's
/// request cap can never drift from what a valid request encodes.
// `MAX_REQUEST_LEN` (9) is far below `u32::MAX`, so the narrowing cast
// cannot truncate; it is itself a fixed protocol constant.
#[allow(clippy::cast_possible_truncation)]
pub const DRIVER_STORE_MAX_REQUEST: u32 = MAX_REQUEST_LEN as u32;

/// Maximum reply payload the driver-store endpoint emits, and the size of
/// the server's per-reply staging buffer. Comfortably holds a full store
/// catalogue (`bundle_id` + decoded bind keys per bundle); a reply that
/// would exceed it fails closed in-band.
pub const DRIVER_STORE_MAX_REPLY: u32 = 64 * 1024;

/// Calls one caller may hold outstanding at the endpoint before its next post
/// fails closed (a fail-closed memory bound, paid by that caller, not a
/// scaling capacity).
pub const DRIVER_STORE_CALLER_DEPTH: usize = 16;

/// Create the well-known read-only `/System` driver-store call endpoint
/// ([`DRIVER_STORE_ENDPOINT`]).
///
/// The endpoint restricts callers to those holding
/// [`tairix_abi::CapabilityId::DRV_LOAD`] (the device manager's authority to
/// read the store); binding such a restricted-sender
/// endpoint requires the `creator` to hold
/// [`tairix_abi::CapabilityId::IPC_BIND_PRIVILEGED`]. The server (the
/// disk-owning kthread) is the single bound receiver and re-checks nothing
/// thereafter.
///
/// # Errors
///
/// The [`Errno`] from [`CallEndpoint::create`] if `creator` lacks the bind
/// authority (fail closed).
pub fn create_driver_store_endpoint<S: Sink + ?Sized>(
    creator: &TaskCapabilities,
    audit: &S,
) -> Result<CallEndpoint, Errno> {
    let mut required_send = CapabilitySet::empty();
    required_send.insert(tairix_abi::CapabilityId::DRV_LOAD);
    CallEndpoint::create(
        EndpointId(DRIVER_STORE_ENDPOINT),
        creator,
        required_send,
        CapabilitySet::empty(),
        CallEndpointLimits {
            max_request: DRIVER_STORE_MAX_REQUEST,
            max_reply: DRIVER_STORE_MAX_REPLY,
            per_sender: DRIVER_STORE_CALLER_DEPTH,
        },
        tairix_abi::RLIMIT_INFINITY,
        audit,
    )
}

/// The firmware endpoint's longest request, a fixed protocol bound far below
/// `u32::MAX`.
#[allow(clippy::cast_possible_truncation)] // A protocol constant of a few dozen bytes.
const FIRMWARE_ENDPOINT_MAX_REQUEST: u32 = FIRMWARE_MAX_REQUEST as u32;

/// The firmware endpoint's longest reply, a fixed protocol bound far below
/// `u32::MAX`.
#[allow(clippy::cast_possible_truncation)] // A protocol constant of some tens of KiB.
const FIRMWARE_ENDPOINT_MAX_REPLY: u32 = FIRMWARE_MAX_REPLY as u32;

/// Calls one driver may hold outstanding at the firmware endpoint: it reads
/// one chunk at a time.
pub const FIRMWARE_CALLER_DEPTH: usize = 2;

/// Create the firmware endpoint ([`DRIVER_FIRMWARE_ENDPOINT`]), restricted
/// to the holders of its grant: the store grants it only to a driver it
/// loads from a bundle carrying firmware.
///
/// # Errors
///
/// The [`Errno`] from [`CallEndpoint::create`] if `creator` lacks the bind
/// authority (fail closed).
pub fn create_firmware_endpoint<S: Sink + ?Sized>(
    creator: &TaskCapabilities,
    audit: &S,
) -> Result<CallEndpoint, Errno> {
    let mut required_send = CapabilitySet::empty();
    required_send.insert(tairix_abi::CapabilityId::IPC_ENDPOINT);
    CallEndpoint::create(
        EndpointId(DRIVER_FIRMWARE_ENDPOINT),
        creator,
        required_send,
        CapabilitySet::empty(),
        CallEndpointLimits {
            max_request: FIRMWARE_ENDPOINT_MAX_REQUEST,
            max_reply: FIRMWARE_ENDPOINT_MAX_REPLY,
            per_sender: FIRMWARE_CALLER_DEPTH,
        },
        tairix_abi::RLIMIT_INFINITY,
        audit,
    )
}

/// Which bundle each driver the store loaded from a bundle carrying firmware
/// runs, one entry per node and one per process. A reload of a node replaces
/// its entry, an unload forgets the driver, and each load of a bundle
/// carrying firmware first drops the entries of nodes the tree no longer
/// holds, so the record never outgrows the live tree however often a device
/// comes and goes. A process recorded drops any entry an ended process of the
/// same id left unforgotten, so a reused id is never served another bundle.
#[derive(Default)]
pub struct FirmwareLoads(RefCell<Vec<FirmwareLoad>>);

/// One driver loaded with firmware.
#[derive(Copy, Clone)]
struct FirmwareLoad {
    node: u32,
    process: u64,
    bundle: u32,
}

impl FirmwareLoads {
    /// Make room to record one more load, before the driver it would record
    /// exists, dropping the loads of nodes that are not `live`.
    fn reserve(&self, live: impl Fn(u32) -> bool) -> Result<(), Errno> {
        let mut loads = self.0.borrow_mut();
        loads.retain(|load| live(load.node));
        loads.try_reserve(1).map_err(|_| Errno::OutOfMemory)
    }

    /// Record that `process` runs `bundle`, loaded for `node`; room was made
    /// first ([`Self::reserve`]).
    fn record(&self, node: u32, process: u64, bundle: u32) {
        let mut loads = self.0.borrow_mut();
        loads.retain(|load| load.node != node && load.process != process);
        loads.push(FirmwareLoad {
            node,
            process,
            bundle,
        });
    }

    /// Forget the driver `process`, which is being unloaded.
    fn forget(&self, process: u64) {
        self.0.borrow_mut().retain(|load| load.process != process);
    }

    /// The bundle the store loaded `process` from, where that bundle carries
    /// firmware.
    fn bundle_of(&self, process: u64) -> Option<u32> {
        self.0
            .borrow()
            .iter()
            .find(|load| load.process == process)
            .map(|load| load.bundle)
    }
}

/// Resolves a matched hardware-tree `node_id` to the resource grants the
/// loaded driver receives, read from the **live** inventory.
///
/// A [`StoreRequest::Load`] names the `node_id` the device manager matched
/// against the catalogue; the kernel mints exactly that node's grants and
/// nothing more (no ambient authority, the grants originate
/// kernel-side). Resolution MUST consult the live tree, not a boot snapshot:
/// a user-space bus driver publishes its enumerated children at runtime
/// through `hw_emit_node`, and the device manager loads a driver for such a
/// child the instant it appears. Resolving
/// against a frozen snapshot would fail every runtime-emitted node closed and
/// stall the recursive bus chain.
pub trait HwNodeResolver: HwDriverTree {
    /// The resource grants of the live non-root node `node_id`, or `None`
    /// when no live non-root node has that id (fail closed). The returned grants are owned so resolution holds no live-tree
    /// lock across the spawn.
    fn resolve_resources(&self, node_id: u32) -> Option<Vec<HwResource>>;
}

impl HwNodeResolver for HwTreeStore {
    fn resolve_resources(&self, node_id: u32) -> Option<Vec<HwResource>> {
        HwTreeStore::resolve_resources(self, node_id)
    }
}

/// The kernel-side mechanism the driver-store server keeps in its trusted
/// base to serve a [`StoreRequest::Load`] (only *policy*,
/// the matching, lives in the user-space device manager).
///
/// It bundles the signed-load inputs ([`SpawnDriverLoader`] needs) the
/// device manager must never see — the driver-signing trust anchors, the
/// gate capability set, and the architecture process-spawn seam — together
/// with the live hardware tree the server resolves a matched `node_id` to
/// its resource grants against.
///
/// All references are borrowed for the life of the serve loop on the
/// disk-owning kthread's frame; the context holds no authority of its own.
pub struct StoreServeContext<'a> {
    /// Driver-signing trust anchor(s) the load gate verifies every bundle
    /// against — the kernel's embedded key(s).
    pub trusted: &'a [Ed25519PublicKey],
    /// The capability set the load gate intersects each manifest request
    /// with; holds `CAP_DRV_LOAD` so a user-space driver
    /// can be admitted, plus the delegatable resource caps a driver's class
    /// may request (`crate::unlock_service::autoload_caps`).
    pub caps: CapabilitySet,
    /// The architecture process-creation seam each verified driver is
    /// spawned through.
    pub spawn: &'a dyn DriverProcessSpawn,
    /// The **live** hardware inventory a matched `node_id` is resolved
    /// against to mint exactly that node's resource grants (no ambient authority, the grants originate
    /// kernel-side). Backed by [`crate::hwtree_store::HW_TREE`] in
    /// production, so a node a user-space bus driver emits at runtime is
    /// resolvable the moment it is published — never a
    /// frozen boot snapshot.
    pub nodes: &'a dyn HwNodeResolver,
}

/// Decode and serve one driver-store [`StoreRequest`] against `service`,
/// returning the status-framed reply bytes to hand back to the caller.
///
/// * [`StoreRequest::Catalogue`] → one entry per accepted store bundle: its
///   opaque `bundle_id` (a stable index into the deterministic store scan)
///   and the bind table the kernel decoded from its signed manifest
///   ([`driver_store::encode_catalogue_reply`]). No bytes
///   and no `/System` path cross to the caller.
/// * [`StoreRequest::Load`] → resolve the named `bundle_id` to its path in
///   the pre-scanned `store` and the matched `node_id` to its resource
///   grants in the live tree, run the full signed load gate, and spawn
///   the driver into its own process with **only** those grants
///   ([`SpawnDriverLoader`]); the reply carries the
///   loaded driver's handle.
///
/// `store` is the one scan of the read-only `/System` store performed once
/// at serve start ([`serve_system_store`]); neither a catalogue nor a load
/// re-reads or re-verifies the whole store, so serving a request is O(1) in
/// the number of bundles, not a full re-scan. A load
/// reads only the single matched bundle's bytes to spawn it.
///
/// Every error — a malformed request, an out-of-range `bundle_id`, an
/// unknown `node_id`, a gate refusal, a reply that will not fit
/// [`DRIVER_STORE_MAX_REPLY`] — is encoded as an in-band error reply rather
/// than dropped. The reply is never silently
/// truncated.
#[must_use]
pub fn build_reply<F>(
    service: &SystemFileService<'_, F>,
    ctx: &StoreServeContext<'_>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    request: &[u8],
    audit: &dyn Sink,
) -> Vec<u8>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let mut buf = alloc::vec![0u8; DRIVER_STORE_MAX_REPLY as usize];
    let written = encode_reply_into(&mut buf, service, ctx, store, firmware, request, audit);
    buf.truncate(written);
    buf
}

/// Encode the reply for `request` into `buf`, returning the byte count.
///
/// Factored out of [`build_reply`] so the "the chosen reply did not fit the
/// bound" recovery is expressed once: any encoder [`Errno`] (e.g. a
/// catalogue larger than [`DRIVER_STORE_MAX_REPLY`]) is reported in-band as
/// a status-only error reply, which always fits.
fn encode_reply_into<F>(
    buf: &mut [u8],
    service: &SystemFileService<'_, F>,
    ctx: &StoreServeContext<'_>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    request: &[u8],
    audit: &dyn Sink,
) -> usize
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let result = match StoreRequest::decode(request) {
        Err(err) => driver_store::encode_error_reply(buf, err),
        Ok(StoreRequest::Catalogue) => catalogue_reply(buf, service, store),
        Ok(StoreRequest::Load { bundle_id, node_id }) => {
            let matched = Matched { bundle_id, node_id };
            load_reply(buf, service, ctx, store, firmware, matched, audit)
        }
        Ok(StoreRequest::Unload { handle }) => {
            firmware.forget(handle);
            unload_reply(buf, ctx, handle)
        }
        Ok(StoreRequest::ReadConfig { which }) => config_reply(buf, service, which),
    };
    result.unwrap_or_else(|err| {
        // The chosen reply did not fit `DRIVER_STORE_MAX_REPLY`; report the
        // failure in band. A status-only frame always fits the buffer.
        driver_store::encode_error_reply(buf, err).unwrap_or(0)
    })
}

/// Frame the catalogue from `store`: one entry per bundle accepted so far, whose
/// `bundle_id` is its index in the order they were scanned, and whether that is the
/// whole of them.
///
/// `store` is the single scan [`serve_system_store`] makes of the
/// read-only `/System` store; framing the catalogue re-reads nothing. No bundle bytes and no `/System` path leave the
/// kernel — only the opaque id and the decoded keys the device manager
/// matches against.
fn catalogue_reply<F>(
    buf: &mut [u8],
    service: &SystemFileService<'_, F>,
    store: &DriverStore,
) -> Result<usize, Errno>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let drivers = store.drivers();
    let mut items: Vec<CatalogueItem<'_>> = Vec::with_capacity(drivers.len());
    for (index, driver) in drivers.iter().enumerate() {
        items.push(CatalogueItem {
            // The scan only ever adds to the store, so a later `Load` resolves the
            // same id to the same bundle.
            bundle_id: u32::try_from(index).map_err(|_| Errno::LengthOutOfRange)?,
            first: service
                .folder_of(driver.path())
                .is_some_and(is_first_folder),
            bind_keys: driver.bind_keys(),
        });
    }
    driver_store::encode_catalogue_reply(buf, &items, store.is_whole())
}

/// Read one whitelisted `/System/Settings/` configuration file off the
/// mounted `/System` volume and frame its bytes.
///
/// The device manager reads `network.conf` / `system.conf` here — over the
/// always-mounted read-only store endpoint — because the general VFS path
/// is not mounted until the root is, yet it must configure
/// interfaces on the same read-only volume the drivers autoload from. The
/// read is confined strictly below the volume's settings tree to the
/// closed [`tairix_abi::driver_store::SystemConfigFile`] set, under the same
/// bootstrap identity as a bundle read, and adds no authority; an absent
/// file is a benign in-band
/// [`Errno::NotFound`] (the device manager reads it as "no configuration"),
/// never an empty success.
fn config_reply<F>(
    buf: &mut [u8],
    service: &SystemFileService<'_, F>,
    which: tairix_abi::driver_store::SystemConfigFile,
) -> Result<usize, Errno>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let mut bytes = Vec::new();
    match service.read_system_config(which, &mut bytes) {
        Ok(()) => driver_store::encode_config_reply(buf, &bytes),
        Err(err) => driver_store::encode_error_reply(buf, err),
    }
}

/// Resolve `bundle_id` and `node_id`, run the signed load gate, spawn the
/// driver, and frame its handle.
///
/// `bundle_id` indexes the same deterministic scan a [`StoreRequest::Catalogue`]
/// exposed; `node_id` names the matched hardware-tree node whose resource
/// requests the loaded driver is granted — and nothing more. Every refusal
/// (unknown id, gate failure) is surfaced in band.
fn load_reply<F>(
    buf: &mut [u8],
    service: &SystemFileService<'_, F>,
    ctx: &StoreServeContext<'_>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    matched: Matched,
    audit: &dyn Sink,
) -> Result<usize, Errno>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let _first = APP_STORE.read_first();
    match load_matched_driver(service, ctx, store, firmware, matched, audit) {
        Ok(handle) => driver_store::encode_load_reply(buf, handle),
        Err(err) => driver_store::encode_error_reply(buf, err),
    }
}

/// Tear down the driver instance named by `handle` through the kernel
/// teardown seam ([`DriverProcessSpawn::terminate_driver`]) and frame the
/// status-only reply.
///
/// The symmetric partner of [`load_reply`]: the device manager unloads a
/// driver whose matched hardware-tree node has vanished. The endpoint's
/// `CAP_DRV_LOAD` send-capability requirement already gates the caller, so
/// this adds no further check — it drives the *mechanism* the device
/// manager's *policy* selected. Teardown is idempotent; a `handle` naming no
/// live driver surfaces [`Errno::NotFound`] in band rather than failing the
/// frame.
fn unload_reply(buf: &mut [u8], ctx: &StoreServeContext<'_>, handle: u64) -> Result<usize, Errno> {
    match ctx.spawn.terminate_driver(handle) {
        Ok(()) => driver_store::encode_unload_reply(buf),
        Err(err) => driver_store::encode_error_reply(buf, err),
    }
}

/// The load mechanism behind [`load_reply`]: index `bundle_id` into the
/// pre-scanned `store`, resolve `node_id`'s grants from the live tree, and
/// run [`SpawnDriverLoader`].
///
/// Returns the spawned driver's handle, or the fail-closed [`Errno`] of the
/// first failed step: an out-of-range `bundle_id`
/// ([`Errno::NotFound`]), a `node_id` the live tree does not hold
/// ([`Errno::DeviceOffline`]: ids are never reissued, so it names a device
/// that has gone), or the signed-gate refusal the loader maps from
/// `drvhost::HostError`. Only the
/// one matched bundle's bytes are read (by [`SpawnDriverLoader`]); the store
/// is not re-scanned.
fn load_matched_driver<F>(
    service: &SystemFileService<'_, F>,
    ctx: &StoreServeContext<'_>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    Matched { bundle_id, node_id }: Matched,
    audit: &dyn Sink,
) -> Result<u64, Errno>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let index = usize::try_from(bundle_id).map_err(|_| Errno::NotFound)?;
    let driver = store.drivers().get(index).ok_or(Errno::NotFound)?;
    // The grants the loaded driver receives originate kernel-side, from the
    // **live** tree's matched node — never from the (untrusted) caller
    // (no ambient authority). Resolving against the live
    // inventory (not a boot snapshot) is what lets a node a user-space bus
    // driver published at runtime through `hw_emit_node` be loaded the moment
    // it appears. A node no longer in the tree fails closed.
    let mut resources = ctx
        .nodes
        .resolve_resources(node_id)
        .ok_or(Errno::DeviceOffline)?;
    // A bundle carrying firmware gives its driver the firmware endpoint, and
    // the record of which bundle it runs is room made before it exists.
    let carries_firmware = service.has_firmware(driver.path());
    if carries_firmware {
        firmware.reserve(|node| ctx.nodes.is_live(node))?;
        resources.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        resources.push(HwResource::endpoint(DRIVER_FIRMWARE_ENDPOINT));
    }
    // Thread the matched node's id into the loader so the kernel records it
    // against the spawned driver: a child the driver later publishes through
    // `hw_emit_node` is parented under *this* node, and the driver cannot
    // forge its tree position.
    // Admission checks, after minting the grants, that the tree the node was
    // resolved in still holds it.
    let node = tairix_kernel_core::DriverNode {
        id: node_id,
        tree: ctx.nodes,
    };
    let mut loader =
        SpawnDriverLoader::new(ctx.trusted, service, audit, ctx.spawn, &[], Some(node));
    let handle = loader.load(driver.path(), &resources, &ctx.caps)?;
    if carries_firmware {
        firmware.record(node_id, handle.as_u64(), bundle_id);
    }
    Ok(handle.as_u64())
}

/// A store bundle and the hardware-tree node it was matched for.
#[derive(Copy, Clone)]
struct Matched {
    bundle_id: u32,
    node_id: u32,
}

/// Drain at most one read from the firmware `endpoint` and answer it from
/// the caller's own bundle, returning `true` if one was served.
pub fn serve_firmware<F>(
    service: &SystemFileService<'_, F>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    scratch: &mut Vec<u8>,
    endpoint: &CallEndpoint,
    audit: &dyn Sink,
) -> bool
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let RecvCall::Received(call) = endpoint.recv_call(usize::MAX) else {
        return false;
    };
    let refusal;
    let reply: &[u8] = match firmware_reply(
        service,
        store,
        firmware,
        call.sender,
        &call.request,
        scratch,
    ) {
        Ok(()) => {
            if let Ok(read) = FirmwareRead::decode(&call.request) {
                if read.offset == 0 {
                    audit_firmware(audit, call.sender, Ok(read.name));
                }
            }
            scratch
        }
        Err(err) => {
            audit_firmware(audit, call.sender, Err(err));
            refusal = tairix_abi::reply::encode_status_reply(Err(err));
            &refusal
        }
    };
    if let Ok(woken) = endpoint.reply_with(call, reply, audit) {
        tairix_kernel_core::call_woken(&woken);
    }
    true
}

/// Record that the store served `process` the start of the firmware file
/// it names, or refused it a read.
fn audit_firmware(audit: &dyn Sink, process: u64, outcome: Result<&str, Errno>) {
    let (event, level, detail) = match outcome {
        Ok(name) => (
            tairix_kernel_core::AuditEvent::DriverFirmwareRead,
            tairix_log::Level::Info,
            Field {
                key: "name",
                value: FieldValue::Str(name),
            },
        ),
        Err(errno) => (
            tairix_kernel_core::AuditEvent::DriverFirmwareRefused,
            tairix_log::Level::Warn,
            Field {
                key: "errno",
                value: FieldValue::SignedInt(i64::from(errno.as_i32())),
            },
        ),
    };
    tairix_log::log(
        audit,
        &tairix_log::Event {
            level,
            id: event.id(),
            message: event.message(),
            fields: &[
                Field {
                    key: "process",
                    value: FieldValue::UnsignedInt(process),
                },
                detail,
            ],
        },
    );
}

/// Answer the firmware read `request` posted by process `sender` into
/// `reply`, kept between reads so a read allocates nothing once the first
/// has: part of a file of the bundle the store loaded `sender` from. A sender
/// the store loaded from no bundle carrying firmware reads nothing.
///
/// # Errors
///
/// [`Errno::PermissionDenied`] for a sender loaded with no firmware, or the
/// refusal of the request or the read.
pub fn firmware_reply<F>(
    service: &SystemFileService<'_, F>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    sender: u64,
    request: &[u8],
    reply: &mut Vec<u8>,
) -> Result<(), Errno>
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let read = FirmwareRead::decode(request)?;
    let bundle = firmware.bundle_of(sender).ok_or(Errno::PermissionDenied)?;
    let driver = usize::try_from(bundle)
        .ok()
        .and_then(|index| store.drivers().get(index))
        .ok_or(Errno::NotFound)?;
    reply.clear();
    reply
        .try_reserve_exact(firmware::READ_REPLY_HEADER_LEN + read.len as usize)
        .map_err(|_| Errno::OutOfMemory)?;
    reply.resize(firmware::READ_REPLY_HEADER_LEN, 0);
    let size = service.read_firmware(driver.path(), read.name, read.offset, read.len, reply)?;
    firmware::encode_read_reply(reply, size)
}

/// The one scan of the mounted `/System` store: what both the catalogue and the
/// load resolve against.
///
/// Made **once**, by [`serve_system_store`]: the store is read-only at runtime, so
/// every bundle is read and bind-decoded exactly once, not once per catalogue and
/// once per load. It goes a bundle at a time, the folders the boot goes on from
/// first, so what is asked of the store meanwhile is answered in between and no
/// device waits for a driver it has nothing to do with to be read.
struct StoreScan<'p> {
    walk: StoreWalk,
    /// What is left of the folder being read.
    folder: alloc::vec::IntoIter<String>,
    /// The buffer each bundle's manifest is read into.
    image: Vec<u8>,
    /// Its place at the disk, before the programs waiting to be read, while it has one
    /// and there is more of the store to read.
    place: Option<FirstRead<'p>>,
}

impl<'p> StoreScan<'p> {
    fn begin<F>(service: &SystemFileService<'_, F>, place: Option<FirstRead<'p>>) -> Self
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        Self {
            walk: service.walk_store(),
            folder: Vec::new().into_iter(),
            image: Vec::new(),
            place,
        }
    }

    /// Let the first of the `programs` waiting be read, the device manager that asks for
    /// what has been found so far, and the rest of the store then, before any other:
    /// `task`, the caller, parks meanwhile.
    fn give_way(&mut self, programs: &'p AppStore, task: Option<u64>) {
        // Its old place goes first, or the program behind it could never be read.
        let unread = self.place.take().is_some();
        self.place = task.filter(|_| unread).map(|task| programs.read_next(task));
    }

    /// Whether a bundle of the folders read first may still be unread.
    fn first_left(&self) -> bool {
        self.walk.first_left() || self.folder.len() > 0
    }

    /// Scan one more bundle into `store`, or look into one more folder, answering
    /// whether there was any left. Once there is not, `store` is whole.
    fn step<F>(
        &mut self,
        service: &SystemFileService<'_, F>,
        store: &mut DriverStore,
        audit: &dyn Sink,
    ) -> bool
    where
        F: FilesystemRead + FilesystemSecurity + ?Sized,
    {
        if let Some(path) = self.folder.next() {
            store.scan(service, &path, &mut self.image, audit);
            return true;
        }
        if let Some(folder) = service.next_folder(&mut self.walk) {
            self.folder = folder.into_iter();
            return true;
        }
        self.walk.audit(audit);
        store.close();
        self.place = None;
        false
    }
}

/// Drain at most one received call from `endpoint`, serve it against
/// `service` and `ctx`, reply, and wake the parked caller. Returns `true` if
/// a call was served, `false` if none was pending (the kthread should park).
///
/// This never blocks: [`CallEndpoint::recv_call`] returns
/// immediately, and the per-arch kthread loop parks between calls. The wake
/// is co-located with the reply so a served caller is always re-readied
/// (a no-op before the boot path installs the wait-queue arch hook), and it
/// is **targeted**: the reply hands back the poster's scheduler id captured
/// at post time, so exactly that caller is unparked — never a broadcast
/// that would spuriously ready every other parked caller (wake-one, not a
/// thundering herd).
pub fn serve_pending<F>(
    service: &SystemFileService<'_, F>,
    ctx: &StoreServeContext<'_>,
    store: &DriverStore,
    firmware: &FirmwareLoads,
    endpoint: &CallEndpoint,
    audit: &dyn Sink,
) -> bool
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    // The in-kernel server takes the request buffer whole, so it imposes no
    // buffer bound: `usize::MAX` never yields `TooLarge`, and an empty queue
    // means the kthread should park.
    let RecvCall::Received(call) = endpoint.recv_call(usize::MAX) else {
        return false;
    };
    let reply = build_reply(service, ctx, store, firmware, &call.request, audit);
    // The answer is written into the room the call came in, so it needs no
    // memory. A refusal (oversize / unknown ticket) is itself fail-closed and
    // audited inside the endpoint; the affected caller's own poll then
    // observes the unanswered ticket fail-closed. On success wake exactly
    // the threads the answer concerns.
    if let Ok(woken) = endpoint.reply_with(call, &reply, audit) {
        tairix_kernel_core::call_woken(&woken);
    }
    true
}

/// Serve the read-only `/System` driver-store file-read IPC endpoint over
/// the already-mounted `volume` **for the life of the system** — the
/// never-returning body the disk-owning kthread runs in place of the bare
/// [`crate::shared_block::DriverStoreService::hold`] park (Design D D2b-2,
/// a-2).
///
/// It builds one [`SystemFileService`] over `volume` (the root-backed VFS
/// mounted once), binds the well-known driver-store
/// [`CallEndpoint`] under `binder` (which must hold
/// [`tairix_abi::CapabilityId::IPC_BIND_PRIVILEGED`] — see
/// [`crate::unlock_service::store_endpoint_binder_caps`]), registers it in
/// the kernel call-endpoint registry so the `ipc_call` syscall handler can
/// resolve it, then loops: drain one pending call ([`serve_pending`]) or
/// **park** off the run queue through `coop` when none is pending
/// (never a busy-yield). Every served caller is woken by
/// [`serve_pending`].
///
/// `volume`, the [`SystemFileService`] built over it, and the endpoint all
/// live on the calling kthread's frame for the whole serve loop; the
/// kthread's device bring-up chain stays suspended beneath this call, so the
/// borrowed device backing (DMA pool, MMIO map, IRQ waiter, virtio host)
/// stays live with no `'static` promotion (the
/// metal-proven device-driving model is unchanged).
///
/// `ctx` carries the kernel-side load mechanism (trust anchors, gate
/// capabilities, the architecture spawn seam) and the **live** hardware
/// inventory a matched `node_id` is resolved against, so a
/// [`StoreRequest::Load`] runs the signed gate and spawn on this
/// kthread's frame (the device manager owns
/// matching policy only). The read-only `/System` store is scanned **once**
/// here, between the requests it serves, and cached for the life of the serve loop, so
/// no request triggers a re-scan. The folders the boot goes on from are read before the
/// first of them, and before any program: `first` is that place at the disk. The rest
/// are read behind one program, and before the others.
///
/// # Errors
///
/// Returns a stable stage string fail-closed, **without**
/// entering the serve loop, if the file service cannot open the mounted
/// volume, the endpoint cannot be bound (`binder` lacks the privileged bind
/// authority), or its well-known id is already registered. The caller then
/// parks the kthread without a live endpoint, so an `ipc_call` to the store
/// fails closed with `NotFound` rather than blocking. The success arm never
/// returns (the [`Infallible`] `Ok` is never produced).
pub fn serve_system_store(
    volume: &mut dyn RootVolume,
    ctx: &StoreServeContext<'_>,
    binder: &TaskCapabilities,
    coop: &CooperativeYield<'_>,
    audit: &dyn Sink,
    first: FirstRead<'_>,
) -> Result<Infallible, &'static str> {
    let service = SystemFileService::open(volume, SYSTEM_VOLUME_STORE_PATH)
        .map_err(|_| "driver-store: /System mount unreadable for the file service")?;
    let endpoint = Arc::new(
        create_driver_store_endpoint(binder, audit)
            .map_err(|_| "driver-store: could not bind the driver-store endpoint")?,
    );
    let firmware_endpoint = Arc::new(
        create_firmware_endpoint(binder, audit)
            .map_err(|_| "driver-store: could not bind the firmware endpoint")?,
    );
    // Only a driver the store loads holds the firmware endpoint's grant, so
    // it goes first: a store endpoint left bound by a refusal would be
    // answered by nothing.
    tairix_kernel_core::callreg::register(firmware_endpoint.clone(), audit)
        .map_err(|_| "driver-store: firmware endpoint id already bound")?;
    if tairix_kernel_core::callreg::register(endpoint.clone(), audit).is_err() {
        tairix_kernel_core::callreg::unregister(firmware_endpoint.id());
        return Err("driver-store: driver-store endpoint id already bound");
    }
    let firmware = FirmwareLoads::default();
    let mut firmware_scratch = Vec::new();
    // The driver store is now reachable. Wake any reactive observer parked
    // on `hw_tree_wait` (the user-space `devmgr`) so it re-attempts its
    // catalogue fetch: the endpoint binds *after* the boot tree settles, so
    // without this nudge a manager that fetched the catalogue before the
    // bind would have fail-softed to empty and never retried. The node set is unchanged; the re-evaluation is idempotent.
    crate::hwtree_store::HW_TREE.bump();
    let mut store = DriverStore::default();
    let mut scan = StoreScan::begin(&service, Some(first));
    // Nobody is answered before the folders the boot goes on from have been read:
    // a catalogue without their drivers is no use to it.
    while scan.first_left() && scan.step(&service, &mut store, audit) {}
    let task = crate::unlock_service::store_service_task();
    scan.give_way(&APP_STORE, task);
    // Filed once for the server's life, under each endpoint's key, so a
    // request posted between an empty drain and the park still finds it and
    // no park asks the heap again. Refused, or with no published id, it parks
    // bare: the dispatch loop's wait-for-interrupt re-step still re-runs the
    // body.
    if let Some(task) = task {
        for id in [endpoint.id().0, firmware_endpoint.id().0] {
            let key = tairix_kernel_core::endpoint_key(id);
            let _ = tairix_kernel_core::SERVE_WAITQ.register_keyed(
                key,
                task,
                tairix_kernel_core::NO_DEADLINE,
            );
        }
    }
    loop {
        let stored = serve_pending(&service, ctx, &store, &firmware, &endpoint, audit);
        let read = serve_firmware(
            &service,
            &store,
            &firmware,
            &mut firmware_scratch,
            &firmware_endpoint,
            audit,
        );
        let scanned = !store.is_whole();
        if scanned && !scan.step(&service, &mut store, audit) {
            // Whoever was answered with a part of the store asks again.
            crate::hwtree_store::HW_TREE.bump();
        }
        if stored || read || scanned {
            // One request, one bundle, is one unit of work, and the gap before the
            // next is this loop's safe boundary: a caller keeping the queue full
            // must not keep the dispatcher from the turns it is owed.
            let _ = tairix_kernel_core::yield_if_owed();
            continue;
        }
        coop.park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::NullSink;

    use core::cell::RefCell;

    use tairix_abi::driver_store::{
        decode_catalogue_reply, decode_load_reply, decode_unload_reply, reply_status, StoreRequest,
        LOAD_REQUEST_LEN, UNLOAD_REQUEST_LEN,
    };
    use tairix_abi::hwtree::{HwResource, HW_NODE_ROOT};
    use tairix_abi::{
        CapabilityId, DriverBindKey, DriverKind, DriverManifest, HwDeviceClass, HwMatchKey, HwNode,
        ABI_VERSION_CURRENT, DRIVER_MANIFEST_MAGIC, DRIVER_MANIFEST_MAX_BIND_KEYS,
    };
    use tairix_crypto::Ed25519SecretKey;
    use tairix_kernel_core::test_boot::HostBoot;

    use crate::system_files::SystemFileService;
    use crate::test_support::MockRootFs;

    /// Deterministic driver-signing seed for the test trust anchor; a
    /// distinct key models an untrusted signer.
    const TEST_SEED: [u8; 32] = *b"tairix-store-srv-test-signing/v1";

    fn signing_key() -> Ed25519SecretKey {
        Ed25519SecretKey::from_seed(&TEST_SEED)
    }

    fn untrusted_key() -> Ed25519SecretKey {
        let mut seed = TEST_SEED;
        seed[0] ^= 0xFF;
        Ed25519SecretKey::from_seed(&seed)
    }

    fn pubkey_of(sk: &Ed25519SecretKey) -> Ed25519PublicKey {
        sk.public_key()
    }

    /// Build a signed `kind = UserSpace` `.rxe` bundle exactly as the build
    /// glue does: the signature covers
    /// `header[..WIRE_LEN-64] || cap_body || bind_table || payload`.
    fn build_signed_bundle(
        sk: &Ed25519SecretKey,
        caps: &[CapabilityId],
        bind_keys: &[DriverBindKey],
        payload: &[u8],
    ) -> Vec<u8> {
        let signer_pubkey: [u8; 32] = *sk.public_key().as_bytes();
        let mut manifest = DriverManifest {
            magic: DRIVER_MANIFEST_MAGIC,
            abi_version: ABI_VERSION_CURRENT,
            kind: DriverKind::UserSpace,
            bind_key_count: u8::try_from(bind_keys.len()).expect("bind keys fit u8"),
            capability_count: u16::try_from(caps.len()).expect("caps fit u16"),
            syscall_table_hash: tairix_kernel_syscall::SYSCALL_TABLE_HASH,
            signer_pubkey,
            signature: [0u8; 64],
        };
        let mut cap_body = Vec::new();
        for c in caps {
            cap_body.extend_from_slice(&c.as_u16().to_le_bytes());
        }
        let mut bind_body = Vec::new();
        for k in bind_keys {
            bind_body.extend_from_slice(&k.to_le_bytes());
        }
        let header = manifest.to_le_bytes();
        let signed_end = DriverManifest::WIRE_LEN - 64;
        let mut message = Vec::new();
        message.extend_from_slice(&header[..signed_end]);
        message.extend_from_slice(&cap_body);
        message.extend_from_slice(&bind_body);
        message.extend_from_slice(payload);
        manifest.signature = *sk.sign(&message).as_bytes();
        let mut out = Vec::new();
        out.extend_from_slice(&manifest.to_le_bytes());
        out.extend_from_slice(&cap_body);
        out.extend_from_slice(&bind_body);
        out.extend_from_slice(payload);
        out
    }

    /// One recorded `spawn_driver`: the bundle bytes, the granted capability
    /// set, the matched node's resource grants, and the matched node id with
    /// whether the tree it was forwarded with holds it.
    type RecordedSpawn = (Vec<u8>, CapabilitySet, Vec<HwResource>, Option<(u32, bool)>);

    /// Records every `spawn_driver` (so a test can assert the gate forwarded
    /// exactly the matched node's grants) and every `terminate_driver`
    /// handle (so the unload-serving test can assert the server drove the
    /// teardown seam).
    struct RecordingSpawn {
        calls: RefCell<Vec<RecordedSpawn>>,
        terminations: RefCell<Vec<u64>>,
    }

    impl RecordingSpawn {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                terminations: RefCell::new(Vec::new()),
            }
        }
    }

    impl DriverProcessSpawn for RecordingSpawn {
        fn spawn_driver(
            &self,
            _path: &str,
            rxe: &[u8],
            granted: CapabilitySet,
            grants: &[HwResource],
            _args: &[&[u8]],
            node: Option<tairix_kernel_core::DriverNode<'_>>,
        ) -> Result<u64, Errno> {
            let mut calls = self.calls.borrow_mut();
            let pid = 0x4242 + u64::try_from(calls.len()).expect("few spawns");
            calls.push((
                rxe.to_vec(),
                granted,
                grants.to_vec(),
                node.map(|node| (node.id, node.tree.is_live(node.id))),
            ));
            Ok(pid)
        }

        fn terminate_driver(&self, handle: u64) -> Result<(), Errno> {
            self.terminations.borrow_mut().push(handle);
            // Handle 0 stands in for an already-gone driver so the server's
            // fail-closed unload path is exercised too.
            if handle == 0 {
                Err(Errno::NotFound)
            } else {
                Ok(())
            }
        }
    }

    /// A spawn that must never be reached (the load fails before spawning).
    struct NoSpawn;
    impl DriverProcessSpawn for NoSpawn {
        fn spawn_driver(
            &self,
            _path: &str,
            _rxe: &[u8],
            _granted: CapabilitySet,
            _grants: &[HwResource],
            _args: &[&[u8]],
            _node: Option<tairix_kernel_core::DriverNode<'_>>,
        ) -> Result<u64, Errno> {
            panic!("the load must fail closed before spawning");
        }

        fn terminate_driver(&self, _handle: u64) -> Result<(), Errno> {
            panic!("this test never unloads a driver");
        }
    }

    fn service_with(files: &[(&str, &[u8])]) -> MockRootFs {
        let mut fs = MockRootFs::new();
        for (path, bytes) in files {
            fs.add_file(path, bytes);
        }
        fs
    }

    fn gate_caps() -> CapabilitySet {
        let mut set = CapabilitySet::empty();
        set.insert(CapabilityId::DRV_LOAD);
        set.insert(CapabilityId::MMIO_MAP);
        set.insert(CapabilityId::MEM_DMA);
        set
    }

    /// A keyboard node `id` keyed by `key`, carrying the MMIO + DMA grants a
    /// matched driver receives.
    fn keyboard_node(id: u32, key: HwMatchKey) -> HwNode {
        let mut node = HwNode::new(id, 1, HwDeviceClass::Input);
        node.push_match_key(key).expect("key fits");
        node.push_resource(HwResource::mmio(0x0a00_0000, 0x200))
            .expect("mmio fits");
        node.push_resource(HwResource::dma(
            0x3fff_ffff,
            0x1000,
            tairix_abi::DmaCoherence::Snooped,
        ))
        .expect("dma fits");
        node
    }

    fn tree_with(key: HwMatchKey) -> [HwNode; 2] {
        tree_of(2, key)
    }

    fn tree_of(id: u32, key: HwMatchKey) -> [HwNode; 2] {
        [
            HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Root),
            keyboard_node(id, key),
        ]
    }

    /// A [`HwNodeResolver`] backed by a fixed `&[HwNode]` slice, standing in
    /// for the global live [`crate::hwtree_store::HW_TREE`] so a test drives
    /// the load gate with an explicit node set.
    struct SliceNodes<'a>(&'a [HwNode]);
    impl tairix_kernel_core::HwNodeLiveness for SliceNodes<'_> {
        fn is_live(&self, node_id: u32) -> bool {
            self.0.iter().any(|node| node.id() == node_id)
        }
    }
    impl HwDriverTree for SliceNodes<'_> {
        fn driver_admitted(&self, _node_id: u32, _generation: u64, _publishes: bool) {}
        fn driver_released(
            &self,
            _node_id: u32,
            _generation: u64,
            _ending: tairix_abi::driver::DriverEnding,
        ) {
        }
    }
    impl HwNodeResolver for SliceNodes<'_> {
        fn resolve_resources(&self, node_id: u32) -> Option<Vec<HwResource>> {
            self.0
                .iter()
                .find(|node| !node.is_root() && node.id() == node_id)
                .map(|node| node.resources().to_vec())
        }
    }

    /// The whole of `service`'s store, by the scan the serve path makes once, so a
    /// test resolves `bundle_id`s exactly as production.
    fn store_of(service: &SystemFileService<'_, MockRootFs>) -> DriverStore {
        let mut store = DriverStore::default();
        let mut scan = StoreScan::begin(service, None);
        while scan.step(service, &mut store, &NullSink) {}
        store
    }

    fn ctx<'a>(
        trusted: &'a [Ed25519PublicKey],
        spawn: &'a dyn DriverProcessSpawn,
        nodes: &'a dyn HwNodeResolver,
    ) -> StoreServeContext<'a> {
        StoreServeContext {
            trusted,
            caps: gate_caps(),
            spawn,
            nodes,
        }
    }

    fn catalogue(
        service: &SystemFileService<'_, MockRootFs>,
        ctx: &StoreServeContext<'_>,
    ) -> Vec<u8> {
        catalogue_of(service, ctx, &store_of(service))
    }

    /// The reply to a catalogue asked for while `store` is what has been scanned.
    fn catalogue_of(
        service: &SystemFileService<'_, MockRootFs>,
        ctx: &StoreServeContext<'_>,
        store: &DriverStore,
    ) -> Vec<u8> {
        let mut req = [0u8; 8];
        let n = StoreRequest::Catalogue.encode(&mut req).expect("encode");
        build_reply(
            service,
            ctx,
            store,
            &FirmwareLoads::default(),
            &req[..n],
            &NullSink,
        )
    }

    /// The buses' drivers and the input devices' are known before any other bundle is
    /// read, and a catalogue asked for then says that it is not the whole and ranks what
    /// they name exactly over all that is to come; each keeps its id as the rest are
    /// added.
    #[test]
    fn a_catalogue_asked_for_early_holds_what_the_boot_goes_on_from() {
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        let exact = tairix_abi::driver::EXACT_BIND_PRIORITY;
        let bundles = [
            ("audio/pwm", exact, 1),
            ("bus_usb/xhci", exact, 2),
            ("display/panel", exact + 5, 3),
            ("input/hid", 5, 4),
            ("storage/disk", exact, 5),
        ];
        for (path, priority, device) in bundles {
            let keys = [DriverBindKey::new(priority, HwMatchKey::virtio(device))];
            let bundle = build_signed_bundle(&sk, &[], &keys, b"program");
            fs.add_file(&alloc::format!("/System/Drivers/{path}/Run"), &bundle);
        }
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let nodes = SliceNodes(&[]);
        let ctx = ctx(&[], &NoSpawn, &nodes);
        let listed = |store: &DriverStore| {
            let reply = catalogue_of(&service, &ctx, store);
            let entries = decode_catalogue_reply(&reply).expect("a catalogue");
            let whole = entries.is_whole();
            let mut keys = [DriverBindKey::new(0, HwMatchKey::virtio(0)); 16];
            let listed: Vec<_> = entries
                .map(|entry| {
                    let entry = entry.expect("an entry");
                    entry.decode_keys(&mut keys).expect("its keys");
                    (entry.bundle_id, keys[0].priority, keys[0].key)
                })
                .collect();
            (whole, listed)
        };

        let mut store = DriverStore::default();
        let mut scan = StoreScan::begin(&service, None);
        while scan.first_left() {
            assert!(scan.step(&service, &mut store, &NullSink));
        }
        let rank = driver_store::FIRST_FOLDER_RANK;
        let early = [
            (0, rank | exact, HwMatchKey::virtio(2)),
            (1, 5, HwMatchKey::virtio(4)),
        ];
        assert_eq!(listed(&store), (false, early.to_vec()));

        while scan.step(&service, &mut store, &NullSink) {}
        let (whole, all) = listed(&store);
        assert!(whole);
        assert_eq!(all[..2], early);
        let rest: Vec<_> = all[2..].iter().map(|&(_, at, key)| (at, key)).collect();
        let later = [(exact, 1), (exact + 5, 3), (exact, 5)];
        assert_eq!(
            rest,
            later.map(|(at, device)| (at, HwMatchKey::virtio(device)))
        );
    }

    /// The scan gives its place up to the one program waiting, takes the next, and keeps
    /// nobody waiting once the whole store has been read.
    #[test]
    fn the_rest_of_the_store_is_read_behind_one_program() {
        static PROGRAMS: AppStore = AppStore::pending([0; 32]);
        let boot = HostBoot::claim();
        let mut fs = MockRootFs::new();
        fs.add_file("/System/Drivers/audio/hda/Run", b"not a bundle");
        let program = PROGRAMS.read_first();
        let scanning = boot.spawn(move || {
            let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
            let mut scan = StoreScan::begin(&service, Some(PROGRAMS.read_first()));
            let mut store = DriverStore::default();
            scan.give_way(&PROGRAMS, Some(boot.task()));
            let before = scan.place.is_some();
            while scan.step(&service, &mut store, &NullSink) {}
            let after = scan.place.is_some();
            scan.give_way(&PROGRAMS, Some(boot.task()));
            (before, after, scan.place.is_some())
        });
        boot.until_blocked(scanning.id());
        drop(program);
        assert_eq!(scanning.join(), (true, false, false));
    }

    #[test]
    fn a_catalogue_request_frames_accepted_bundles_with_their_bind_keys() {
        let kbd_keys = [DriverBindKey::new(5, HwMatchKey::virtio(0x1234))];
        let blk_keys = [DriverBindKey::new(3, HwMatchKey::virtio(2))];
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/kbd/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &kbd_keys, b"kbd"),
        );
        fs.add_file(
            "/System/Drivers/storage/blk/Run",
            &build_signed_bundle(&sk, &[], &blk_keys, b"blk"),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let spawn = NoSpawn;
        let nodes = SliceNodes(&[]);
        let reply = catalogue(&service, &ctx(&[], &spawn, &nodes));

        let mut kbuf =
            [DriverBindKey::new(0, HwMatchKey::virtio(0)); DRIVER_MANIFEST_MAX_BIND_KEYS as usize];
        let mut seen: Vec<(u32, DriverBindKey)> = decode_catalogue_reply(&reply)
            .expect("ok frame")
            .map(|entry| {
                let entry = entry.expect("entry");
                let n = entry.decode_keys(&mut kbuf).expect("keys");
                assert_eq!(n, 1, "each test bundle declares one bind key");
                (entry.bundle_id, kbuf[0])
            })
            .collect();
        seen.sort_by_key(|(id, _)| *id);
        // Two accepted bundles, with stable scan-order ids 0 and 1.
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, 0);
        assert_eq!(seen[1].0, 1);
        let keys: Vec<HwMatchKey> = seen.iter().map(|(_, k)| k.key).collect();
        assert!(keys.contains(&HwMatchKey::virtio(0x1234)));
        assert!(keys.contains(&HwMatchKey::virtio(2)));
    }

    #[test]
    fn a_malformed_bundle_is_skipped_from_the_catalogue() {
        let keys = [DriverBindKey::new(5, HwMatchKey::virtio(0x1234))];
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/good/Run",
            &build_signed_bundle(&sk, &[], &keys, b"ok"),
        );
        fs.add_file("/System/Drivers/input/bad/Run", b"not-a-bundle");
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let spawn = NoSpawn;
        let nodes = SliceNodes(&[]);
        let reply = catalogue(&service, &ctx(&[], &spawn, &nodes));
        let count = decode_catalogue_reply(&reply).expect("ok frame").count();
        assert_eq!(count, 1, "the malformed bundle is skipped, never fatal");
    }

    #[test]
    fn a_load_spawns_the_matched_signed_driver_with_the_nodes_resources() {
        let key = HwMatchKey::virtio(0x1234);
        let keys = [DriverBindKey::new(5, key)];
        let payload = b"the-usb-hid-rxe-bytes";
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/usb_hid/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &keys, payload),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);

        // The single accepted bundle has scan id 0; load it for node 2.
        let req = StoreRequest::Load {
            bundle_id: 0,
            node_id: 2,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        // The reply carries the spawned driver's process id as its handle —
        // the unique, teardown-resolvable identity. It must be the recording
        // spawn's pid, not the driver host's per-instance counter (which is
        // `1` for every driver, since a fresh host is built per load, and
        // could neither be unloaded nor distinguished). Reporting the host
        // counter is the bug that left every driver at handle=1 and broke
        // hot-plug unload/reload.
        let handle = decode_load_reply(&reply).expect("the load succeeds and returns a handle");
        assert_eq!(
            handle, 0x4242,
            "the reported handle is the spawned PID, not the host's counter"
        );

        let calls = spawn.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, payload, "the verified payload is spawned");
        assert!(
            calls[0].1.contains(CapabilityId::MMIO_MAP),
            "the manifest∩caller grant reaches the spawn"
        );
        assert_eq!(
            calls[0].2,
            alloc::vec![
                HwResource::mmio(0x0a00_0000, 0x200),
                HwResource::dma(0x3fff_ffff, 0x1000, tairix_abi::DmaCoherence::Snooped)
            ],
            "the matched node's resource requests are minted, and nothing more"
        );
        assert_eq!(
            calls[0].3,
            Some((2, true)),
            "the matched node is threaded with the tree it was resolved in (§18.3)"
        );
    }

    #[test]
    fn a_load_resolves_a_node_emitted_after_the_scan_against_the_live_tree() {
        // The chain-breaking regression: a user-space bus driver publishes a
        // child at runtime (`hw_emit_node`) *after* the store scan, and the
        // device manager loads a driver for it. Resolving the matched node's
        // grants against a frozen boot snapshot would fail closed here and
        // stall the recursive bus chain; resolving against the live tree
        // (`HwTreeStore`) loads it.
        use crate::hwtree_store::HwTreeStore;

        let key = HwMatchKey::virtio(0x1234);
        let keys = [DriverBindKey::new(5, key)];
        let payload = b"runtime-emitted-rxe";
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/usb_hid/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &keys, payload),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let store = store_of(&service);

        // The live tree at scan time holds only the root — the device node
        // does not exist yet (a stale `ctx.tree` snapshot would freeze this).
        let live = HwTreeStore::new();
        live.seed(alloc::vec![HwNode::new(
            1,
            HW_NODE_ROOT,
            HwDeviceClass::Root
        )])
        .expect("a fresh store seeds");

        // A bus driver publishes the device at runtime; the kernel assigns
        // its id. Build the requested-resource node exactly as an emitter
        // would (id is kernel-owned, supplied as 0).
        let mut emitted = HwNode::new(0, 1, HwDeviceClass::Input);
        emitted.push_match_key(key).expect("key fits");
        emitted
            .push_resource(HwResource::mmio(0x0a00_0000, 0x200))
            .expect("mmio fits");
        emitted
            .push_resource(HwResource::dma(
                0x3fff_ffff,
                0x1000,
                tairix_abi::DmaCoherence::Snooped,
            ))
            .expect("dma fits");
        let node_id = live.publish_child(1, emitted).expect("an id is free");

        let serve_ctx = ctx(&trusted, &spawn, &live);
        let req = StoreRequest::Load {
            bundle_id: 0,
            node_id,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        let handle = decode_load_reply(&reply)
            .expect("a node emitted after the scan still resolves against the live tree");
        assert_ne!(handle, 0, "the runtime-emitted node loads");

        let calls = spawn.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].2,
            alloc::vec![
                HwResource::mmio(0x0a00_0000, 0x200),
                HwResource::dma(0x3fff_ffff, 0x1000, tairix_abi::DmaCoherence::Snooped)
            ],
            "the runtime-emitted node's grants are minted from the live tree, not a snapshot"
        );
        assert_eq!(
            calls[0].3,
            Some((node_id, true)),
            "the live node is threaded with the live tree, so a grandchild it emits is parented under it (§18.3)"
        );
    }

    #[test]
    fn a_load_with_an_out_of_range_bundle_id_is_in_band_not_found() {
        let key = HwMatchKey::virtio(0x1234);
        let keys = [DriverBindKey::new(5, key)];
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/usb_hid/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &keys, b"x"),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = NoSpawn;
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);

        let req = StoreRequest::Load {
            bundle_id: 99,
            node_id: 2,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        assert_eq!(reply_status(&reply), Err(Errno::NotFound));
    }

    #[test]
    fn a_load_for_a_node_the_tree_no_longer_holds_is_in_band_device_offline() {
        let key = HwMatchKey::virtio(0x1234);
        let keys = [DriverBindKey::new(5, key)];
        let sk = signing_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/usb_hid/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &keys, b"x"),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = NoSpawn;
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);

        let req = StoreRequest::Load {
            bundle_id: 0,
            node_id: 0xDEAD,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        assert_eq!(reply_status(&reply), Err(Errno::DeviceOffline));
    }

    #[test]
    fn an_untrusted_bundle_load_fails_closed_in_band() {
        let key = HwMatchKey::virtio(0x1234);
        let keys = [DriverBindKey::new(5, key)];
        // Bundle signed by an untrusted key: the gate refuses it.
        let sk = untrusted_key();
        let mut fs = MockRootFs::new();
        fs.add_file(
            "/System/Drivers/input/usb_hid/Run",
            &build_signed_bundle(&sk, &[CapabilityId::MMIO_MAP], &keys, b"x"),
        );
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        // Trust anchor is the *production* signing key, not `sk`.
        let trusted = [pubkey_of(&signing_key())];
        let spawn = NoSpawn;
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);

        let req = StoreRequest::Load {
            bundle_id: 0,
            node_id: 2,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        assert!(
            reply_status(&reply).is_err(),
            "an untrusted bundle never loads"
        );
    }

    #[test]
    fn an_unload_drives_the_teardown_seam_and_frames_ok() {
        // The device manager unloads a driver whose matched node vanished:
        // the server drives the kernel teardown seam with the handle and
        // frames a status-only success reply.
        let mut fs = service_with(&[]);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let spawn = RecordingSpawn::new();
        let nodes = SliceNodes(&[]);
        let store = store_of(&service);
        let serve_ctx = ctx(&[], &spawn, &nodes);

        let req = StoreRequest::Unload { handle: 0x4242 };
        let mut rbuf = [0u8; UNLOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        assert_eq!(decode_unload_reply(&reply), Ok(()));
        assert_eq!(
            spawn.terminations.borrow().as_slice(),
            &[0x4242],
            "the server drove the teardown seam with the requested handle"
        );
    }

    #[test]
    fn an_unload_of_an_already_gone_handle_is_in_band_not_found() {
        // Tearing down a handle naming no live driver is the benign,
        // idempotent miss the device manager may hit when it diffs the same
        // vanished node twice; the server surfaces it in band, never a panic.
        let mut fs = service_with(&[]);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let spawn = RecordingSpawn::new();
        let nodes = SliceNodes(&[]);
        let store = store_of(&service);
        let serve_ctx = ctx(&[], &spawn, &nodes);

        // Handle 0 is the recording double's stand-in for an already-gone
        // driver (it returns `NotFound`).
        let req = StoreRequest::Unload { handle: 0 };
        let mut rbuf = [0u8; UNLOAD_REQUEST_LEN];
        let n = req.encode(&mut rbuf).expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &rbuf[..n],
            &NullSink,
        );
        assert_eq!(reply_status(&reply), Err(Errno::NotFound));
        assert_eq!(spawn.terminations.borrow().as_slice(), &[0]);
    }

    #[test]
    fn a_malformed_request_is_an_in_band_error_reply() {
        let mut fs = service_with(&[]);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let spawn = NoSpawn;
        let nodes = SliceNodes(&[]);
        let store = store_of(&service);
        let serve_ctx = ctx(&[], &spawn, &nodes);
        // Opcode 0xFF is unknown → OutOfRange (decode), surfaced in band.
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &FirmwareLoads::default(),
            &[0xFF],
            &NullSink,
        );
        assert_eq!(reply_status(&reply), Err(Errno::OutOfRange));
    }

    /// A [`YieldHandle`] the serve loop must never reach: the fail-closed
    /// bind path returns before the loop, so neither `park` nor `yield_now`
    /// may fire.
    struct UnreachableYielder;
    impl tairix_kernel_core::YieldHandle for UnreachableYielder {
        fn yield_now(&mut self) {
            panic!("serve_system_store must not yield on the fail-closed bind path");
        }
        fn park(&mut self) {
            panic!("serve_system_store must not park on the fail-closed bind path");
        }
    }

    /// `serve_system_store` fails closed — returning a stable stage string
    /// **without** registering the well-known endpoint or entering the serve
    /// loop — when its binder lacks `CAP_IPC_BIND_PRIVILEGED` and so cannot
    /// bind the restricted-sender driver-store endpoint. An `ipc_call` to the store then resolves nothing and fails
    /// closed with `NotFound` rather than blocking forever.
    #[test]
    fn serve_system_store_without_bind_authority_fails_closed_and_registers_nothing() {
        use tairix_caps::CapabilitySet;
        use tairix_kernel_core::CooperativeYield;
        use tairix_kernel_sec::captable::{ProcessId, TaskCapabilities};
        use tairix_kernel_sec::identity::UserId;

        // Guard against a leaked binding from an earlier aborted run so the
        // assertion reflects this call alone (the registry is process-global).
        tairix_kernel_core::callreg::unregister(EndpointId(DRIVER_STORE_ENDPOINT));
        tairix_kernel_core::callreg::unregister(EndpointId(DRIVER_FIRMWARE_ENDPOINT));

        let mut volume = service_with(&[("/System/Drivers/input/usb_hid/Run", b"BUNDLE")]);
        // A binder holding no capabilities — in particular not
        // `IPC_BIND_PRIVILEGED` — may not bind a restricted-sender endpoint.
        let binder = TaskCapabilities::derive(
            ProcessId(0x5b4),
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            &NullSink,
        )
        .expect("derived");
        let mut yielder = UnreachableYielder;
        let coop = CooperativeYield::new(&mut yielder);

        let spawn = NoSpawn;
        let nodes = SliceNodes(&[]);
        let serve_ctx = ctx(&[], &spawn, &nodes);
        let first = APP_STORE.read_first();
        let err = serve_system_store(&mut volume, &serve_ctx, &binder, &coop, &NullSink, first)
            .expect_err("an unprivileged binder cannot bind the store endpoint");
        assert_eq!(
            err,
            "driver-store: could not bind the driver-store endpoint"
        );
        for id in [DRIVER_STORE_ENDPOINT, DRIVER_FIRMWARE_ENDPOINT] {
            assert!(
                !tairix_kernel_core::callreg::contains(EndpointId(id)),
                "a refused bind must leave the registry untouched"
            );
        }
    }

    const RADIO: &str = "/System/Drivers/network/radio/Run";
    const KEYBOARD: &str = "/System/Drivers/input/kbd/Run";

    /// A store holding a radio bundle that carries firmware and a keyboard
    /// bundle that does not, both binding `key`.
    fn radio_store(sk: &Ed25519SecretKey, key: HwMatchKey) -> MockRootFs {
        let keys = [DriverBindKey::new(5, key)];
        let mut fs = MockRootFs::new();
        fs.add_file(
            RADIO,
            &build_signed_bundle(sk, &[CapabilityId::MMIO_MAP], &keys, b"radio"),
        );
        fs.add_file(
            "/System/Drivers/network/radio/Firmware/radio.bin",
            b"0123456789",
        );
        fs.add_file(
            KEYBOARD,
            &build_signed_bundle(sk, &[CapabilityId::MMIO_MAP], &keys, b"kbd"),
        );
        fs
    }

    fn bundle_id(store: &DriverStore, path: &str) -> u32 {
        let index = store
            .drivers()
            .iter()
            .position(|driver| driver.path() == path)
            .expect("the bundle was scanned");
        u32::try_from(index).expect("few bundles")
    }

    fn load(
        service: &SystemFileService<'_, MockRootFs>,
        ctx: &StoreServeContext<'_>,
        store: &DriverStore,
        firmware: &FirmwareLoads,
        path: &str,
        node_id: u32,
    ) -> u64 {
        let request = StoreRequest::Load {
            bundle_id: bundle_id(store, path),
            node_id,
        };
        let mut rbuf = [0u8; LOAD_REQUEST_LEN];
        let n = request.encode(&mut rbuf).expect("encode");
        let reply = build_reply(service, ctx, store, firmware, &rbuf[..n], &NullSink);
        decode_load_reply(&reply).expect("the driver loads")
    }

    fn read_as(
        service: &SystemFileService<'_, MockRootFs>,
        store: &DriverStore,
        firmware: &FirmwareLoads,
        sender: u64,
        name: &str,
    ) -> Result<(u32, Vec<u8>), Errno> {
        let read = FirmwareRead {
            name,
            offset: 2,
            len: 4,
        };
        let mut request = [0u8; FIRMWARE_MAX_REQUEST];
        let n = read.encode(&mut request).expect("encode");
        let mut reply = Vec::new();
        firmware_reply(service, store, firmware, sender, &request[..n], &mut reply)?;
        firmware::decode_read_reply(&reply).map(|(size, bytes)| (size, bytes.to_vec()))
    }

    #[test]
    fn only_a_bundle_carrying_firmware_grants_its_driver_the_firmware_endpoint() {
        let key = HwMatchKey::virtio(0x1234);
        let sk = signing_key();
        let mut fs = radio_store(&sk, key);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);
        let firmware = FirmwareLoads::default();

        load(&service, &serve_ctx, &store, &firmware, RADIO, 2);
        load(&service, &serve_ctx, &store, &firmware, KEYBOARD, 2);
        let calls = spawn.calls.borrow();
        let grant = HwResource::endpoint(DRIVER_FIRMWARE_ENDPOINT);
        assert_eq!(
            calls[0].2,
            alloc::vec![
                HwResource::mmio(0x0a00_0000, 0x200),
                HwResource::dma(0x3fff_ffff, 0x1000, tairix_abi::DmaCoherence::Snooped),
                grant,
            ]
        );
        assert!(!calls[1].2.contains(&grant));
    }

    #[test]
    fn a_driver_reads_firmware_from_its_own_bundle_and_no_other_process_does() {
        let key = HwMatchKey::virtio(0x1234);
        let sk = signing_key();
        let mut fs = radio_store(&sk, key);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);
        let firmware = FirmwareLoads::default();

        let radio = load(&service, &serve_ctx, &store, &firmware, RADIO, 2);
        let keyboard = load(&service, &serve_ctx, &store, &firmware, KEYBOARD, 2);
        assert_eq!(
            read_as(&service, &store, &firmware, radio, "radio.bin"),
            Ok((10, b"2345".to_vec()))
        );
        assert_eq!(
            read_as(&service, &store, &firmware, radio, "absent.bin"),
            Err(Errno::NotFound)
        );
        for stranger in [keyboard, 0x9999] {
            assert_eq!(
                read_as(&service, &store, &firmware, stranger, "radio.bin"),
                Err(Errno::PermissionDenied)
            );
        }
        let climbing = [2, b'.', b'.', 0, 0, 0, 0, 1, 0, 0, 0];
        let mut reply = Vec::new();
        assert_eq!(
            firmware_reply(&service, &store, &firmware, radio, &climbing, &mut reply),
            Err(Errno::BadMagic)
        );
    }

    /// A driver that ended unforgotten leaves its entry; a later driver given
    /// the same process id is served its own bundle, never the ended one's.
    #[test]
    fn a_reused_process_id_is_served_its_own_bundle() {
        let firmware = FirmwareLoads::default();
        firmware.reserve(|_| true).expect("room");
        firmware.record(1, 7, 10);
        firmware.reserve(|_| true).expect("room");
        firmware.record(2, 7, 20);
        assert_eq!(firmware.bundle_of(7), Some(20));
        assert_eq!(
            firmware.0.borrow().len(),
            1,
            "the ended driver's entry gone"
        );
    }

    /// The firmware endpoint serves a driver loaded with firmware, records a
    /// file's first read and every refusal, and refuses any other caller.
    #[test]
    fn the_firmware_endpoint_serves_its_driver_and_records_what_it_decides() {
        use tairix_kernel_sec::identity::UserId;
        use tairix_kernel_sec::ProcessId;

        let key = HwMatchKey::virtio(0x1234);
        let sk = signing_key();
        let mut fs = radio_store(&sk, key);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);
        let firmware = FirmwareLoads::default();
        let radio = load(&service, &serve_ctx, &store, &firmware, RADIO, 2);

        let binder_caps = crate::unlock_service::store_endpoint_binder_caps();
        let binder = TaskCapabilities::derive(
            crate::unlock_service::UNLOCK_TASK,
            UserId(0),
            binder_caps,
            binder_caps,
            &NullSink,
        )
        .expect("binder record");
        let endpoint = create_firmware_endpoint(&binder, &NullSink).expect("binds");
        let mut grant = CapabilitySet::empty();
        grant.insert(tairix_abi::CapabilityId::IPC_ENDPOINT);
        let sink = crate::test_support::IdSink::default();
        let mut scratch = Vec::new();
        let mut serve = |sender: u64, offset: u32| {
            let caller =
                TaskCapabilities::derive(ProcessId(sender), UserId(0), grant, grant, &NullSink)
                    .expect("caller record");
            let read = FirmwareRead {
                name: "radio.bin",
                offset,
                len: 2,
            };
            let mut request = [0u8; FIRMWARE_MAX_REQUEST];
            let n = read.encode(&mut request).expect("encode");
            endpoint
                .post(
                    &caller,
                    sender,
                    &request[..n],
                    u64::MAX,
                    tairix_abi::RLIMIT_INFINITY,
                    &NullSink,
                )
                .expect("posts");
            assert!(serve_firmware(
                &service,
                &store,
                &firmware,
                &mut scratch,
                &endpoint,
                &sink
            ));
        };
        serve(radio, 0);
        serve(radio, 2);
        serve(0x9999, 0);
        assert_eq!(
            sink.ids()
                .into_iter()
                .filter(
                    |&id| id == tairix_kernel_core::AuditEvent::DriverFirmwareRead.id().0
                        || id == tairix_kernel_core::AuditEvent::DriverFirmwareRefused.id().0
                )
                .collect::<Vec<_>>(),
            [
                tairix_kernel_core::AuditEvent::DriverFirmwareRead.id().0,
                tairix_kernel_core::AuditEvent::DriverFirmwareRefused.id().0
            ],
            "the file's start once, the stranger's refusal once"
        );
    }

    #[test]
    fn a_nodes_firmware_follows_it_to_the_driver_loaded_last_and_ends_with_its_unload() {
        let key = HwMatchKey::virtio(0x1234);
        let sk = signing_key();
        let mut fs = radio_store(&sk, key);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let tree = tree_with(key);
        let nodes = SliceNodes(&tree);
        let serve_ctx = ctx(&trusted, &spawn, &nodes);
        let store = store_of(&service);
        let firmware = FirmwareLoads::default();

        let first = load(&service, &serve_ctx, &store, &firmware, RADIO, 2);
        let second = load(&service, &serve_ctx, &store, &firmware, RADIO, 2);
        assert_ne!(first, second);
        assert_eq!(
            read_as(&service, &store, &firmware, first, "radio.bin"),
            Err(Errno::PermissionDenied)
        );
        assert!(read_as(&service, &store, &firmware, second, "radio.bin").is_ok());

        let mut rbuf = [0u8; UNLOAD_REQUEST_LEN];
        let n = StoreRequest::Unload { handle: second }
            .encode(&mut rbuf)
            .expect("encode");
        let reply = build_reply(
            &service,
            &serve_ctx,
            &store,
            &firmware,
            &rbuf[..n],
            &NullSink,
        );
        assert_eq!(decode_unload_reply(&reply), Ok(()));
        assert_eq!(
            read_as(&service, &store, &firmware, second, "radio.bin"),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn a_load_drops_the_firmware_record_of_a_node_that_has_gone() {
        let key = HwMatchKey::virtio(0x1234);
        let sk = signing_key();
        let mut fs = radio_store(&sk, key);
        let service = SystemFileService::open(&mut fs, "/System/Drivers").expect("mount");
        let trusted = [pubkey_of(&sk)];
        let spawn = RecordingSpawn::new();
        let store = store_of(&service);
        let firmware = FirmwareLoads::default();

        let before = tree_of(2, key);
        let before_nodes = SliceNodes(&before);
        let departed = load(
            &service,
            &ctx(&trusted, &spawn, &before_nodes),
            &store,
            &firmware,
            RADIO,
            2,
        );
        let after = tree_of(3, key);
        let after_nodes = SliceNodes(&after);
        let arrived = load(
            &service,
            &ctx(&trusted, &spawn, &after_nodes),
            &store,
            &firmware,
            RADIO,
            3,
        );
        assert_eq!(firmware.0.borrow().len(), 1, "one entry per live node");
        assert_eq!(
            read_as(&service, &store, &firmware, departed, "radio.bin"),
            Err(Errno::PermissionDenied)
        );
        assert!(read_as(&service, &store, &firmware, arrived, "radio.bin").is_ok());
    }
}
