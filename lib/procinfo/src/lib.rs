//! TAIRiX shared System Information API client helpers (Stage 6).
//!
//! TAIRiX has no `/proc` and no `/sys`: every piece of live system
//! information is read through the typed, versioned, capability-checked
//! `sysinfo-v1` API served by `/System/Services/sysinfod.app/Run`. Several terminal tools speak that API — the umbrella `sysinfo`
//! command, the POSIX-named `ps`, and the `mount` listing — and they share
//! the same request envelope, the same capability-aware call mapping, and
//! the same paged-list walk and row rendering. Sibling userland crates may
//! not depend on one another, so that shared shape lives
//! here, in one place, rather than being copied.
//!
//! # What this crate is
//!
//! A small, dependency-light client toolkit, **not** a data source. It
//! provides:
//!
//! * The [`Transport`] and [`Output`] seams through which a tool issues a
//!   request and writes a line. Keeping them behind object-safe traits is
//!   what lets the consuming tools run against in-memory fixtures with no
//!   kernel, mirroring the seam design of the other userland crates.
//! * [`call`], which frames a
//!   [`SysinfoQueryId`](tairix_abi::sysinfo::SysinfoQueryId) and its typed
//!   payload into the `sysinfo-v1`
//!   [`SysinfoRequestHeader`](tairix_abi::sysinfo::SysinfoRequestHeader)
//!   envelope, issues it, and maps a capability denial onto the
//!   distinguished [`CallError::PermissionDenied`].
//! * [`for_each_process`], the paged process-list walk, plus
//!   [`PROCESS_HEADER`], [`render_process`], and [`state_char`] — the
//!   shared columnar rendering.
//! * [`for_each_mount`] and [`for_each_view`], the paged walks of the attached
//!   volumes and the view bindings onto them, and [`for_each_volume_removal`],
//!   of the volumes that left without being ejected; [`Namespace`], the join that
//!   resolves a path to the binding covering it and that binding's volume;
//!   [`render_binding`], the `source on target type fstype (options)` row;
//!   and the [`volume`] view model every surface turns a mount record into
//!   facts with: [`VolumeBytes`], the availability spellings, and the medium
//!   name.
//! * [`for_each_net_socket`], the paged open-socket-table walk the `ss`
//!   socket-statistics tool renders.
//! * [`for_each_raid_array`] and [`for_each_raid_member`], the paged
//!   composed-array and member-device walks the `sysinfo raid` listing and
//!   the `mdadm` array administrator render.
//! * [`for_each_resolver_server`] and [`for_each_time_server`], the
//!   recursive-resolver and network-time server walks the
//!   `state:net/resolver/servers` and `state:net/time/servers` reads render.
//! * [`render_ip`], [`render_server`], [`render_if_addr`], [`render_mac`],
//!   [`render_route`] and [`render_neighbor`] — the one text spelling of a
//!   network address every surface prints, so a desktop never spells one
//!   address two ways.
//! * [`kstats`] — the shared kernel-statistics fetches (memory pressure,
//!   reclaim ledger, `ramzip` counters, per-CPU load) consumed by both the
//!   resolver and the `sysmon` monitor, plus [`for_each_net_interface`] and
//!   [`for_each_net_bond_member`], the network interface and bond-membership
//!   walks the resolver's per-name lookups and the shell's
//!   resource-selector enumeration both run.
//! * [`for_each_net_neighbor`] and [`for_each_net_route`] — the neighbour-cache
//!   and routing-table walks a network map reads its topology from.
//! * [`walk_pages`](list) and the shared [`ListError`], the generic paging
//!   loop every walk is built on, plus the [`WalkStep`] signal a caller with
//!   its own bound answers to end a walk early without faking a failure;
//!   [`walk_records`] is the loop over decoded records every `for_each_*` walk
//!   is, and [`walk_pages_with`] the loop for a query whose payload carries
//!   more than its page.
//! * [`resolve()`], the userspace `info:`/`stats:` resource-reference resolver:
//!   it maps a parsed [`ResourceRef`](tairix_resref::ResourceRef) onto a
//!   [`SysinfoQueryId`](tairix_abi::sysinfo::SysinfoQueryId), issues it over
//!   the same [`Transport`], and returns the structured [`ResourceResponse`]
//!   (`plans/ALIAS.md` §14) — the one place `info:`/`stats:` are resolved, so
//!   the shell never invents a second resolver or bypasses the System
//!   Information API.
//!
//! Each consuming tool keeps its own argument grammar, usage banner, and
//! error enum; this crate owns only the parts they would otherwise
//! duplicate.
//!
//! # Module map
//!
//! * [`transport`] — the [`Transport`] and [`Output`] seams.
//! * [`request`] — [`call`] and [`CallError`].
//! * [`hwtree`] — the shared paged `HARDWARE_TREE` fetch and the
//!   stable-bus-order / topology-view walk the device-inventory listing
//!   tools (`lspci`, `lsusb`) share.
//! * [`human`] — the human-readable figure rendering the full-screen
//!   viewers share.
//! * [`display`] — how a desktop surface spells a reading (bytes with their
//!   units, rates, shares, spans), shared by the Switchboard and the System
//!   Monitor screensaver.
//! * [`composition`] — the one memory composition: each class's part and
//!   the free remainder closing the whole.
//! * [`kstats`] — the shared kernel-statistics fetches.
//! * [`list`] — the generic paged-list walk and the shared [`ListError`].
//! * [`pressure`] — arming the memory-pressure wake and publishing the band
//!   to this process's gauge, so every caching program does it one way.
//! * [`process`] — the process-list paging walk and row rendering.
//! * [`mount`] — the mount-table paging walk and row rendering.
//! * [`named`] — which attached volume a command line's name means, as
//!   `unmount` and `label` read it.
//! * [`netsock`] — the open-socket-table paging walk.
//! * [`raid`] — the composed-array and member-device paging walks.
//! * [`dma`] — the DMA translation unit, group and node paging walks.
//! * [`netservers`] — the recursive-resolver and network-time server paging
//!   walks.
//! * [`resinfo`] — the structured `info:`/`stats:` response records
//!   ([`ResourceResponse`], [`InfoValue`], [`Metric`]).
//! * [`mod@resolve`] — the `info:`/`stats:` resource-reference resolver.
//! * [`mod@valueread`] — reading a value-backed reference as the byte
//!   stream a stdin-reading tool consumes, for the shell's input
//!   redirection (`cat < info:mem/physical`).
//!
//! # Layering & safety
//!
//! `no_std` (with `alloc`); it depends only on `lib/*` crates — the audited
//! `lib/abi`, the shared reference parser `lib/resref` (so the resolver reuses
//! the one reference grammar rather than embedding a second), and the size
//! ladder in `lib/util` the desktop spellings scale through — and never links
//! a kernel or driver crate. No `unsafe`, and no `unwrap`/`expect`/`panic!` in
//! production paths.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

pub mod audio;
// The production client seams (`IpcTransport`, `NamedSource`) that back the
// `sysinfo`/`ps`/`top` `Run` binaries. Compiled only for a freestanding
// program that opts into the `program` feature (which pulls `tairix-rt`); the
// pure library and host builds never link the runtime.
#[cfg(all(freestanding, feature = "program"))]
pub mod client;
pub mod composition;
pub mod config;
pub mod cputime;
pub mod display;
pub mod dma;
pub mod gpu;
pub mod human;
pub mod hwtree;
pub mod kstats;
pub mod list;
pub mod mount;
pub mod named;
pub mod netaddr;
pub mod netservers;
pub mod netsock;
pub mod nettopo;
pub mod pressure;
pub mod process;
pub mod raid;
pub mod rate;
pub mod request;
pub mod resinfo;
pub mod resolve;
pub mod transport;
pub mod users;
pub mod valueread;
pub mod volume;

#[cfg(test)]
mod testing;

pub use audio::{
    for_each_audio_device, for_each_audio_stream, render_audio_device, render_audio_stream,
    StreamScope, AUDIO_DEVICE_HEADER, AUDIO_PAGE, AUDIO_STREAM_HEADER,
};
#[cfg(all(freestanding, feature = "program"))]
pub use client::{BoundedTransport, IpcTransport, NamedSource, OpenError};
pub use composition::{memory_composition, MemoryPart};
#[cfg(all(freestanding, feature = "program"))]
pub use config::{config_reading, document_reading, system_config};
pub use config::{
    config_reading_of, refusal_began, unreadable_as_it_stands, ConfigFollower, ConfigReading,
    SettingsDocument,
};
pub use cputime::{for_each_cpu_time, CpuTotals, CPU_TIME_PAGE};
pub use dma::{for_each_dma_group, for_each_dma_node, for_each_dma_unit, DMA_PAGE};
pub use gpu::{for_each_gpu_device, gpus_served, render_gpu_device, GPU_DEVICE_HEADER, GPU_PAGE};
pub use human::{
    cpu_feature_flags, format_count, format_load, format_mib, format_size, format_tenths,
    format_uptime, processor_summary, SIZE_WIDTH, UNMEASURED,
};
pub use hwtree::{bus_order, class_label, depth_of, fetch_tree, keep_with_ancestors, HW_TREE_PAGE};
pub use kstats::{
    for_each_cache_ledger, for_each_cpu_load, for_each_desktop_frame_report, for_each_irq,
    for_each_net_bond_member, for_each_net_interface, for_each_reclaim_class, memory_pressure,
    memory_pressure_band, memory_total_bytes, memory_total_for_budget, net_stack_defence,
    platform_compatible, ramzip_stats, service_class, service_state, unanswered_again,
    ANSWER_WITHIN_NS, CACHE_LEDGER_PAGE, CPU_LOAD_PAGE, DESKTOP_FRAME_PAGE, IRQ_PAGE,
    NET_INTERFACE_PAGE, RECLAIM_PAGE, UNANSWERED_RETRY_BASE_NS,
};
pub use list::{field_lossy, walk_pages, walk_pages_with, walk_records, ListError, WalkStep};
pub use mount::{
    covering, for_each_mount, for_each_view, for_each_volume_removal, for_each_volume_service,
    render_binding, render_options, Namespace, MOUNT_PAGE, REMOVAL_PAGE, VIEW_PAGE,
    VOLUME_SERVICE_PAGE,
};
pub use named::{named_volume, Caller, Unnamed};
pub use netaddr::{
    render_if_addr, render_ip, render_mac, render_neighbor, render_route, render_server,
};
pub use netservers::{
    for_each_resolver_server, for_each_time_server, RESOLVER_SERVER_PAGE, TIME_SERVER_PAGE,
};
pub use netsock::{for_each_net_socket, NET_SOCKET_PAGE};
pub use nettopo::{for_each_net_neighbor, for_each_net_route, NET_TOPOLOGY_PAGE};
pub use process::{
    emit_self_scope_omission, for_each_process, render_process, state_char, PROCESS_HEADER,
    PROCESS_PAGE,
};
pub use raid::{for_each_raid_array, for_each_raid_member, RAID_PAGE};
#[cfg(all(freestanding, feature = "program"))]
pub use raid::{raid_arrays, raid_members};
pub use request::{call, CallError};
pub use resinfo::{
    render_limit_bound, Authorization, InfoValue, Metric, MetricKind, Producer, ResetBehavior,
    ResourceResponse, ResponsePayload, Sensitivity, Unit, ValueKind, MAX_INFO_VALUE_LEN,
    MAX_METRIC_NAME_LEN, MAX_QUERY_LEN, RESINFO_VERSION_CURRENT, RESINFO_VERSION_V1,
};
pub use resolve::{
    cpu_info, hostname, online_count, online_cpus, resolve, system_identity, ResolveInfoError,
    CPU_INFO_PAGE,
};
pub use transport::{Output, Transport};
pub use users::{
    first_group, first_user, for_each_group, for_each_user, group_named, group_names, self_account,
    user_name, user_named, user_names, GROUP_DIRECTORY_PAGE, USER_DIRECTORY_PAGE,
};
pub use valueread::{read_value, MAX_VALUE_LEN};

// Every list page holds at least one record and fits one reply whole:
// `sysinfod` refuses a page that does not fit rather than truncating it, and an
// empty page could never advance the walk.
const _: () = {
    use tairix_abi::net_ipc::{
        NetBondMemberRecord, NetInterfaceCountersRecord, NetInterfaceFactsRecord,
        NetInterfaceRatesRecord, NetInterfaceStateRecord, NetNeighborRecord, NetRouteRecord,
        NetServerAddr, NetSocketRecord,
    };
    use tairix_abi::raid_admin::{RaidArrayRecord, RaidMemberRecord};
    use tairix_abi::sysinfo::{
        CacheLedgerRecord, CpuInfoRecord, CpuLoadRecord, CpuTimeRecord, DesktopFrameRecord,
        DmaGroupRecord, DmaNodeRecord, DmaUnitRecord, GroupDirectoryRecord, IrqRecord, MountRecord,
        ProcessRecord, ReclaimClassRecord, UserDirectoryRecord,
    };
    const fn fits(page: u16, record_len: usize) -> bool {
        page >= 1 && page as usize * record_len <= tairix_abi::SYSINFO_REPLY_PAYLOAD_MAX
    }
    assert!(fits(PROCESS_PAGE, ProcessRecord::WIRE_LEN));
    assert!(fits(MOUNT_PAGE, MountRecord::WIRE_LEN));
    assert!(fits(CACHE_LEDGER_PAGE, CacheLedgerRecord::WIRE_LEN));
    assert!(fits(CPU_TIME_PAGE, CpuTimeRecord::WIRE_LEN));
    assert!(fits(CPU_LOAD_PAGE, CpuLoadRecord::WIRE_LEN));
    assert!(fits(CPU_INFO_PAGE, CpuInfoRecord::WIRE_LEN));
    assert!(fits(RAID_PAGE, RaidArrayRecord::WIRE_LEN));
    assert!(fits(RAID_PAGE, RaidMemberRecord::WIRE_LEN));
    assert!(fits(RECLAIM_PAGE, ReclaimClassRecord::WIRE_LEN));
    assert!(fits(IRQ_PAGE, IrqRecord::WIRE_LEN));
    assert!(fits(DMA_PAGE, DmaUnitRecord::WIRE_LEN));
    assert!(fits(DMA_PAGE, DmaGroupRecord::WIRE_LEN));
    assert!(fits(DMA_PAGE, DmaNodeRecord::WIRE_LEN));
    assert!(fits(DESKTOP_FRAME_PAGE, DesktopFrameRecord::WIRE_LEN));
    assert!(fits(NET_INTERFACE_PAGE, NetInterfaceFactsRecord::WIRE_LEN));
    assert!(fits(NET_INTERFACE_PAGE, NetInterfaceStateRecord::WIRE_LEN));
    assert!(fits(
        NET_INTERFACE_PAGE,
        NetInterfaceCountersRecord::WIRE_LEN
    ));
    assert!(fits(NET_INTERFACE_PAGE, NetInterfaceRatesRecord::WIRE_LEN));
    assert!(fits(NET_INTERFACE_PAGE, NetBondMemberRecord::WIRE_LEN));
    assert!(fits(NET_SOCKET_PAGE, NetSocketRecord::WIRE_LEN));
    assert!(fits(NET_TOPOLOGY_PAGE, NetNeighborRecord::WIRE_LEN));
    assert!(fits(NET_TOPOLOGY_PAGE, NetRouteRecord::WIRE_LEN));
    assert!(fits(RESOLVER_SERVER_PAGE, NetServerAddr::WIRE_LEN));
    assert!(fits(TIME_SERVER_PAGE, NetServerAddr::WIRE_LEN));
    assert!(fits(USER_DIRECTORY_PAGE, UserDirectoryRecord::WIRE_LEN));
    assert!(fits(GROUP_DIRECTORY_PAGE, GroupDirectoryRecord::WIRE_LEN));
};
pub use volume::{
    availability_marker, availability_name, medium_name, mount_name, source_kept, source_text,
    standing_name, volume_health_name, write_medium_facts, VolumeBytes,
};
