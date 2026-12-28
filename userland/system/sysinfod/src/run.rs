//! The `Run` entry-point binary of the System Information service, installed at
//! `/System/Services/sysinfod.app/Run` — the long-running user-space service
//! PID 1 `init` launches to answer the `sysinfo` API.
//!
//! This is a **pure-Rust** program: TAIRiX is Rust-only, so it links the Rust
//! userland runtime `tairix-rt` — never the C ABI, which exists solely for
//! programs *not* written in Rust. `tairix-rt` provides `_start`, the
//! per-process stack canary, the panic handler, the `#[global_allocator]`, and
//! the syscall wrappers (`call_create`/`call_recv`/`call_reply`/
//! `call_peer_origin`/`sysinfo_introspect`/`hw_tree_read`); `tairix_rt::entry!`
//! names this program's `main`.
//!
//! # What this service does
//!
//! `sysinfod` is the only server of the `sysinfo` API. At startup it binds the
//! well-known [`tairix_abi::sysinfo::SYSINFO_ENDPOINT`] (an unrestricted-sender
//! call endpoint — any process may query, but the id is a reserved rendezvous
//! the kernel binds only for the `sysinfod` account holding the manifest's
//! `CAP_IPC_BIND_PRIVILEGED`: a squatter could otherwise serve forged system
//! state), announces its readiness, which
//! releases every service ordered after it, and then blocks in a serve loop:
//! receive a request, read the caller's kernel-attested `Origin`
//! (`call_peer_origin`, never a caller claim), run the capability-checked
//! [`tairix_sysinfod::serve`] dispatcher against the production source that
//! reads the kernel's live introspection view, and reply.
//!
//! The dispatcher is the **broker**: it holds the privileged
//! `CAP_SYSINFO_INTROSPECT` (and `CAP_SYSINFO_HW`) and enforces every
//! per-client scope (self vs global, the `CAP_SYSINFO_GLOBAL`/`_KERNEL`/`_HW`
//! gates) against each requester's attested origin before it ever reads the
//! kernel's global introspection view. The kernel primitive always answers
//! with the whole system's state; all narrowing lives here in the audited
//! userland broker.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
// Compiled only for the freestanding service binary, which links the optional
// `tairix-rt` runtime through the default `program` feature. The kernel and
// host tooling build only this crate's *library*, so this module (and
// `tairix-rt`) never enter those builds.
#[cfg(all(freestanding, feature = "program"))]
mod program {
    extern crate alloc;

    use alloc::vec::Vec;
    use core::num::NonZeroUsize;

    use tairix_abi::audio::{AudioDeviceDescriptor, StreamDescriptor};
    use tairix_abi::display_ipc::{
        decode_stats_reply, DisplayRequest, DisplayStats, DISPLAY_ENDPOINT, DISPLAY_STATS_REPLY_LEN,
    };
    use tairix_abi::driver::audio::StreamDirection;
    use tairix_abi::gpu::{
        self, GpuUsage, GPU_STATS_ENDPOINTS, GPU_STATS_REPLY_LEN, GPU_STATS_REQUEST,
    };
    use tairix_abi::hwtree::HW_TREE_READ_START;
    use tairix_abi::net_ipc::{
        NetBondMemberRecord, NetInterfaceCountersRecord, NetInterfaceFactsRecord,
        NetInterfaceRatesRecord, NetInterfaceStateRecord, NetNeighborRecord, NetRouteRecord,
        NetServerAddr, NetSocketRecord, NetStackDefenceCounters, NetstackRequest,
        NETSTACK_ENDPOINT, NETSTACK_LIST_LIMIT_MAX, NETSTACK_MAX_REPLY,
    };
    use tairix_abi::raid_admin::{
        RaidArrayRecord, RaidControlOp, RaidMemberRecord, RAID_CONTROL_ENDPOINT,
        RAID_CONTROL_MAX_REPLY, RAID_CONTROL_MAX_REQUEST, RAID_LIST_LIMIT_MAX,
    };
    use tairix_abi::sysinfo::{
        encode_reply_err, encode_reply_ok, CacheLedgerRecord, CpuInfoRecord, CpuLoadRecord,
        CpuTimeRecord, CrashRecord, DmaGroupRecord, DmaNodeRecord, DmaUnitRecord,
        GroupDirectoryRecord, IntrospectDomain, IrqRecord, KernelMemoryStats, LoadAverage,
        MemoryPressureBand, MemoryPressureStats, MemoryTotal, MountRecord, PlatformCompatible,
        ProcessRecord, RamzipStats, ResourceLimitRecord, SeatRecord, SelfAccountRecord,
        SystemIdentity, Uptime, UserDirectoryRecord, ViewBindingRecord, VolumeIoHealthRecord,
        VolumeIoQueueRecord, VolumeIoStatsRecord, VolumeRemovalRecord, RESOURCE_LIMITS_REPORT_LEN,
        SYSINFO_ENDPOINT, SYSINFO_MAX_REPLY, SYSINFO_MAX_REQUEST, SYSINFO_REPLY_PAYLOAD_MAX,
    };
    use tairix_abi::time::Duration64;
    use tairix_abi::wlan::WlanStatus;
    use tairix_abi::{Errno, LimitKind, PROC_ID_LEN};
    use tairix_audio::stream::{devices, streams};
    use tairix_caps::CapabilitySet;
    use tairix_rt::LogSink;
    use tairix_sysinfod::lists::{page_peer, read_whole};
    use tairix_sysinfod::{
        list_budget, root_platform, serve, Caller, LiveInstances, ProcessScope, SelfReports,
        SysinfoSource, Walks,
    };
    use tairix_util::fallible::read_snapshot;
    use tairix_wlanclient::WlanError;

    /// Calls one caller may hold at the endpoint (a fail-closed memory bound,
    /// paid by that caller): one per calling thread.
    const CALLER_DEPTH: usize = 8;

    /// Read one whole scalar domain (`KernelMemory`/`Identity`/`Uptime`) into
    /// an owned buffer via a single `sysinfo_introspect` call.
    fn read_scalar(domain: IntrospectDomain) -> Result<Vec<u8>, Errno> {
        // A page comfortably larger than any scalar record; the kernel writes
        // only the record's bytes and returns the count.
        let mut buf = [0u8; 256];
        let n = tairix_rt::sysinfo_introspect(domain.as_u32(), 0, &mut buf)
            .map_err(Errno::from_syscall)?;
        let record = buf.get(..n).ok_or(Errno::BadMagic)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(record.len())
            .map_err(|_| Errno::OutOfMemory)?;
        owned.extend_from_slice(record);
        Ok(owned)
    }

    /// Read list `domain` whole, its records concatenated, from one reading
    /// the kernel makes of it.
    fn read_list(domain: IntrospectDomain, record_len: usize) -> Result<Vec<u8>, Errno> {
        read_whole(record_len, |buffer| {
            tairix_rt::sysinfo_introspect(domain.as_u32(), 0, buffer).map_err(Errno::from_syscall)
        })
    }

    /// Read list `domain` whole, decoding each `record_len`-byte record with
    /// `decode`.
    fn decode_list<R>(
        domain: IntrospectDomain,
        record_len: usize,
        decode: fn(&[u8]) -> Result<R, Errno>,
    ) -> Result<Vec<R>, Errno> {
        let bytes = read_list(domain, record_len)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(bytes.len() / record_len)
            .map_err(|_| Errno::OutOfMemory)?;
        for chunk in bytes.chunks_exact(record_len) {
            records.push(decode(chunk)?);
        }
        Ok(records)
    }

    /// The production [`SysinfoSource`]: it answers every query from the
    /// kernel's live introspection primitive (`sysinfo_introspect`) and the
    /// discovered hardware tree (`hw_tree_read`), decoding each wire answer
    /// into the owned records the dispatcher pages. It adds no authority: the
    /// kernel re-checks `CAP_SYSINFO_INTROSPECT` / `CAP_SYSINFO_HW` on every
    /// call.
    struct KernelSysinfoSource {
        /// The most bytes of list a peer service's answer may run to.
        most_bytes: usize,
        /// The board's `compatible`, read once: the root is emitted at boot
        /// and never changes, and an ungated query must not copy the whole
        /// tree each time it is asked.
        platform: core::cell::OnceCell<PlatformCompatible>,
    }

    impl SysinfoSource for KernelSysinfoSource {
        fn process_records(
            &self,
            caller: &Caller,
            scope: ProcessScope,
        ) -> Result<Vec<ProcessRecord>, Errno> {
            let bytes = read_list(IntrospectDomain::Processes, ProcessRecord::WIRE_LEN)?;
            let chunks = bytes.as_chunks::<{ ProcessRecord::WIRE_LEN }>().0;
            let mut records = Vec::new();
            records
                .try_reserve_exact(chunks.len())
                .map_err(|_| Errno::OutOfMemory)?;
            for chunk in chunks {
                let record = ProcessRecord::from_bytes(chunk)?;
                // Self-scope narrowing happens here in the broker: the kernel
                // returns every process, and a self-scoped query keeps only
                // those the attested caller owns.
                if scope == ProcessScope::Caller && record.uid != caller.uid() {
                    continue;
                }
                records.push(record);
            }
            Ok(records)
        }

        fn kernel_memory_stats(&self, _caller: &Caller) -> Result<KernelMemoryStats, Errno> {
            KernelMemoryStats::from_bytes(&read_scalar(IntrospectDomain::KernelMemory)?)
        }

        fn hardware_tree(&self, _caller: &Caller) -> Result<Vec<u8>, Errno> {
            let mut tree = Vec::new();
            let len = read_snapshot(&mut tree, HW_TREE_READ_START, |buf| {
                tairix_rt::hw_tree_read(buf).map_err(Errno::from_syscall)
            })?;
            tree.truncate(len);
            Ok(tree)
        }

        fn platform_compatible(&self, caller: &Caller) -> Result<PlatformCompatible, Errno> {
            if let Some(board) = self.platform.get() {
                return Ok(*board);
            }
            let board = root_platform(&self.hardware_tree(caller)?)?;
            Ok(*self.platform.get_or_init(|| board))
        }

        fn service_standing(
            &self,
            _caller: &Caller,
            name: &str,
        ) -> Result<tairix_abi::ServiceStanding, Errno> {
            use tairix_abi::service_control::{
                decode_introspect_reply, ServiceIntrospectRequest, INTROSPECT_REPLY_LEN,
                REQUEST_LEN, SERVICE_INTROSPECT_ENDPOINT,
            };
            let mut request = [0u8; REQUEST_LEN];
            let len = ServiceIntrospectRequest::Standing { name }.encode(&mut request)?;
            let mut reply = [0u8; INTROSPECT_REPLY_LEN];
            let got = forward(SERVICE_INTROSPECT_ENDPOINT, &request[..len], &mut reply)?;
            decode_introspect_reply(reply.get(..got).ok_or(Errno::BadMagic)?)
        }

        fn service_class(
            &self,
            _caller: &Caller,
            class: &str,
        ) -> Result<tairix_abi::ServiceClass, Errno> {
            use tairix_abi::service_control::{
                decode_class_reply, ServiceIntrospectRequest, INTROSPECT_MAX_REPLY, REQUEST_LEN,
                SERVICE_INTROSPECT_ENDPOINT,
            };
            let mut request = [0u8; REQUEST_LEN];
            let len = ServiceIntrospectRequest::Class { class }.encode(&mut request)?;
            let mut reply = [0u8; INTROSPECT_MAX_REPLY];
            let got = forward(SERVICE_INTROSPECT_ENDPOINT, &request[..len], &mut reply)?;
            decode_class_reply(reply.get(..got).ok_or(Errno::BadMagic)?)
        }

        fn system_identity(&self, _caller: &Caller) -> Result<SystemIdentity, Errno> {
            SystemIdentity::from_bytes(&read_scalar(IntrospectDomain::Identity)?)
        }

        fn uptime(&self, _caller: &Caller) -> Result<Uptime, Errno> {
            Uptime::from_bytes(&read_scalar(IntrospectDomain::Uptime)?)
        }

        fn load_average(&self, _caller: &Caller) -> Result<LoadAverage, Errno> {
            LoadAverage::from_bytes(&read_scalar(IntrospectDomain::LoadAverage)?)
        }

        fn mount_records(&self, _caller: &Caller) -> Result<Vec<MountRecord>, Errno> {
            decode_list(
                IntrospectDomain::Mounts,
                MountRecord::WIRE_LEN,
                MountRecord::from_bytes,
            )
        }

        fn view_records(&self, _caller: &Caller) -> Result<Vec<ViewBindingRecord>, Errno> {
            decode_list(
                IntrospectDomain::Views,
                ViewBindingRecord::WIRE_LEN,
                ViewBindingRecord::from_bytes,
            )
        }

        fn volume_removals(&self, _caller: &Caller) -> Result<Vec<VolumeRemovalRecord>, Errno> {
            decode_list(
                IntrospectDomain::VolumeRemovals,
                VolumeRemovalRecord::WIRE_LEN,
                VolumeRemovalRecord::from_bytes,
            )
        }

        fn user_directory(&self, _caller: &Caller) -> Result<Vec<UserDirectoryRecord>, Errno> {
            decode_list(
                IntrospectDomain::UserDirectory,
                UserDirectoryRecord::WIRE_LEN,
                UserDirectoryRecord::from_bytes,
            )
        }

        fn group_directory(&self, _caller: &Caller) -> Result<Vec<GroupDirectoryRecord>, Errno> {
            decode_list(
                IntrospectDomain::GroupDirectory,
                GroupDirectoryRecord::WIRE_LEN,
                GroupDirectoryRecord::from_bytes,
            )
        }

        fn self_account(&self, caller: &Caller) -> Result<Option<SelfAccountRecord>, Errno> {
            // The kernel-attested uid off this request, never a value the
            // payload carried: a caller can only ever read its own record.
            let mut buf = [0u8; SelfAccountRecord::WIRE_LEN];
            let n = tairix_rt::sysinfo_introspect(
                IntrospectDomain::Account.as_u32(),
                u64::from(caller.uid()),
                &mut buf,
            )
            .map_err(Errno::from_syscall)?;
            if n == 0 {
                return Ok(None);
            }
            SelfAccountRecord::from_bytes(&buf[..n]).map(Some)
        }

        fn cpu_times(&self, _caller: &Caller) -> Result<Vec<CpuTimeRecord>, Errno> {
            decode_list(
                IntrospectDomain::CpuTimes,
                CpuTimeRecord::WIRE_LEN,
                CpuTimeRecord::from_bytes,
            )
        }

        fn seats(&self, _caller: &Caller) -> Result<Vec<SeatRecord>, Errno> {
            decode_list(
                IntrospectDomain::Seats,
                SeatRecord::WIRE_LEN,
                SeatRecord::from_bytes,
            )
        }

        fn memory_pressure(&self, _caller: &Caller) -> Result<MemoryPressureStats, Errno> {
            MemoryPressureStats::from_bytes(&read_scalar(IntrospectDomain::MemoryPressure)?)
        }

        fn memory_pressure_band(&self, _caller: &Caller) -> Result<MemoryPressureBand, Errno> {
            MemoryPressureBand::from_bytes(&read_scalar(IntrospectDomain::MemoryPressureBand)?)
        }

        fn memory_total(&self, _caller: &Caller) -> Result<MemoryTotal, Errno> {
            MemoryTotal::from_bytes(&read_scalar(IntrospectDomain::MemoryTotalBytes)?)
        }

        fn cache_ledger_records(&self, _caller: &Caller) -> Result<Vec<CacheLedgerRecord>, Errno> {
            decode_list(
                IntrospectDomain::CacheLedgers,
                CacheLedgerRecord::WIRE_LEN,
                CacheLedgerRecord::from_bytes,
            )
        }

        fn live_process_instances(&self) -> Result<LiveInstances, Errno> {
            decode_list(
                IntrospectDomain::Processes,
                ProcessRecord::WIRE_LEN,
                |chunk| Ok(ProcessRecord::from_bytes(chunk)?.proc_id),
            )
            .map(LiveInstances::new)
        }

        fn ramzip_stats(&self, _caller: &Caller) -> Result<RamzipStats, Errno> {
            RamzipStats::from_bytes(&read_scalar(IntrospectDomain::Ramzip)?)
        }

        fn cpu_load(&self, _caller: &Caller) -> Result<Vec<CpuLoadRecord>, Errno> {
            decode_list(
                IntrospectDomain::CpuLoad,
                CpuLoadRecord::WIRE_LEN,
                CpuLoadRecord::from_bytes,
            )
        }

        fn cpu_info(&self, _caller: &Caller) -> Result<Vec<CpuInfoRecord>, Errno> {
            decode_list(
                IntrospectDomain::CpuInfo,
                CpuInfoRecord::WIRE_LEN,
                CpuInfoRecord::from_bytes,
            )
        }

        fn net_interface_facts(
            &self,
            _caller: &Caller,
        ) -> Result<Vec<NetInterfaceFactsRecord>, Errno> {
            page_netstack(&NetstackFactsPage, self.most_bytes)
        }

        fn net_interface_state(
            &self,
            _caller: &Caller,
        ) -> Result<Vec<NetInterfaceStateRecord>, Errno> {
            page_netstack(&NetstackStatePage, self.most_bytes)
        }

        fn net_interface_counters(
            &self,
            _caller: &Caller,
        ) -> Result<Vec<NetInterfaceCountersRecord>, Errno> {
            page_netstack(&NetstackCountersPage, self.most_bytes)
        }

        fn net_interface_rates(
            &self,
            _caller: &Caller,
            window: Duration64,
        ) -> Result<Vec<NetInterfaceRatesRecord>, Errno> {
            page_netstack(&NetstackRatesPage { window }, self.most_bytes)
        }

        fn net_stack_defence(&self, _caller: &Caller) -> Result<NetStackDefenceCounters, Errno> {
            read_netstack_defence()
        }

        fn net_sockets(&self, _caller: &Caller) -> Result<Vec<NetSocketRecord>, Errno> {
            page_netstack(&NetstackSocketsPage, self.most_bytes)
        }

        fn net_bond_members(&self, _caller: &Caller) -> Result<Vec<NetBondMemberRecord>, Errno> {
            page_netstack(&NetstackBondMembersPage, self.most_bytes)
        }

        fn net_neighbors(&self, _caller: &Caller) -> Result<Vec<NetNeighborRecord>, Errno> {
            page_netstack(&NetstackNeighborsPage, self.most_bytes)
        }

        fn net_routes(&self, _caller: &Caller) -> Result<Vec<NetRouteRecord>, Errno> {
            page_netstack(&NetstackRoutesPage, self.most_bytes)
        }

        fn net_resolver_servers(&self, _caller: &Caller) -> Result<Vec<NetServerAddr>, Errno> {
            page_netstack(&NetstackResolverServersPage, self.most_bytes)
        }

        fn net_time_servers(&self, _caller: &Caller) -> Result<Vec<NetServerAddr>, Errno> {
            page_netstack(&NetstackTimeServersPage, self.most_bytes)
        }

        fn net_wireless_state(&self, _caller: &Caller) -> Result<Vec<WlanStatus>, Errno> {
            let mut client = tairix_wlanclient::Client::new(ForwardedWlan);
            let radios = client.interfaces().map_err(WlanError::errno)?;
            let mut statuses = Vec::new();
            statuses
                .try_reserve_exact(radios.len())
                .map_err(|_| Errno::OutOfMemory)?;
            statuses.extend(radios.iter().map(|radio| radio.status));
            Ok(statuses)
        }

        fn irqs(&self, _caller: &Caller) -> Result<Vec<IrqRecord>, Errno> {
            decode_list(
                IntrospectDomain::Irqs,
                IrqRecord::WIRE_LEN,
                IrqRecord::from_bytes,
            )
        }

        fn dma_units(&self, _caller: &Caller) -> Result<Vec<DmaUnitRecord>, Errno> {
            decode_list(
                IntrospectDomain::DmaUnits,
                DmaUnitRecord::WIRE_LEN,
                DmaUnitRecord::from_bytes,
            )
        }

        fn dma_groups(&self, _caller: &Caller) -> Result<Vec<DmaGroupRecord>, Errno> {
            decode_list(
                IntrospectDomain::DmaGroups,
                DmaGroupRecord::WIRE_LEN,
                DmaGroupRecord::from_bytes,
            )
        }

        fn dma_nodes(&self, _caller: &Caller) -> Result<Vec<DmaNodeRecord>, Errno> {
            decode_list(
                IntrospectDomain::DmaNodes,
                DmaNodeRecord::WIRE_LEN,
                DmaNodeRecord::from_bytes,
            )
        }

        fn crashes(&self, _caller: &Caller) -> Result<Vec<CrashRecord>, Errno> {
            decode_list(
                IntrospectDomain::Crashes,
                CrashRecord::WIRE_LEN,
                CrashRecord::from_bytes,
            )
        }

        fn volume_io_health(&self, _caller: &Caller) -> Result<Vec<VolumeIoHealthRecord>, Errno> {
            decode_list(
                IntrospectDomain::VolumeIoHealth,
                VolumeIoHealthRecord::WIRE_LEN,
                VolumeIoHealthRecord::from_bytes,
            )
        }

        fn volume_io_stats(&self, _caller: &Caller) -> Result<Vec<VolumeIoStatsRecord>, Errno> {
            decode_list(
                IntrospectDomain::VolumeIoStats,
                VolumeIoStatsRecord::WIRE_LEN,
                VolumeIoStatsRecord::from_bytes,
            )
        }

        fn volume_io_queue(&self, _caller: &Caller) -> Result<Vec<VolumeIoQueueRecord>, Errno> {
            decode_list(
                IntrospectDomain::VolumeIoQueue,
                VolumeIoQueueRecord::WIRE_LEN,
                VolumeIoQueueRecord::from_bytes,
            )
        }

        fn raid_arrays(&self, _caller: &Caller) -> Result<Vec<RaidArrayRecord>, Errno> {
            page_raid(&RaidArraysPage, self.most_bytes)
        }

        fn raid_members(&self, _caller: &Caller) -> Result<Vec<RaidMemberRecord>, Errno> {
            page_raid(&RaidMembersPage, self.most_bytes)
        }

        fn display_device_stats(&self, _caller: &Caller) -> Result<Vec<DisplayStats>, Errno> {
            read_graphics_devices()
        }

        fn gpu_usage(
            &self,
            _caller: &Caller,
            node: u32,
            asked: NonZeroUsize,
        ) -> Result<GpuUsage, Errno> {
            let mut reply = [0u8; GPU_STATS_REPLY_LEN];
            let told = tairix_rt::call_within(
                GPU_STATS_ENDPOINTS.endpoint(node),
                &GPU_STATS_REQUEST,
                &mut reply,
                FORWARD_WITHIN_NS / asked.get() as u64,
            )?;
            gpu::decode_stats_reply(reply.get(..told).unwrap_or(&[]))
        }

        fn audio_devices(&self, _caller: &Caller) -> Result<Vec<AudioDeviceDescriptor>, Errno> {
            let mut transport = ForwardedAudio;
            let mut listed = devices(&mut transport, StreamDirection::Playback)?;
            let sources = devices(&mut transport, StreamDirection::Capture)?;
            listed
                .try_reserve_exact(sources.len())
                .map_err(|_| Errno::OutOfMemory)?;
            listed.extend(sources);
            Ok(listed)
        }

        fn audio_streams(&self, _caller: &Caller) -> Result<Vec<StreamDescriptor>, Errno> {
            streams(&mut ForwardedAudio)
        }

        fn resource_limits(
            &self,
            caller: &Caller,
        ) -> Result<[ResourceLimitRecord; LimitKind::COUNT], Errno> {
            // The per-task-limits domain names its target by ProcId, written
            // into the output buffer on entry (a u64 arg cannot carry it). A
            // client reads only its *own* limits: the broker passes the
            // caller's attested ProcId, never a caller-supplied one.
            let mut buf = [0u8; RESOURCE_LIMITS_REPORT_LEN];
            let proc_id = caller.origin().proc_id().to_le_bytes();
            buf[..PROC_ID_LEN].copy_from_slice(&proc_id);
            let n =
                tairix_rt::sysinfo_introspect(IntrospectDomain::TaskLimits.as_u32(), 0, &mut buf)
                    .map_err(Errno::from_syscall)?;
            if n < RESOURCE_LIMITS_REPORT_LEN {
                return Err(Errno::BufferTooSmall);
            }
            // Decode the positional per-kind report, one record per LimitKind.
            let mut out = [ResourceLimitRecord::new(
                LimitKind::AddressSpaceBytes,
                tairix_abi::ResourceLimit::UNLIMITED,
                0,
            ); LimitKind::COUNT];
            for (index, slot) in out.iter_mut().enumerate() {
                let base = index * ResourceLimitRecord::WIRE_LEN;
                *slot = ResourceLimitRecord::from_bytes(
                    &buf[base..base + ResourceLimitRecord::WIRE_LEN],
                )?;
            }
            Ok(out)
        }
    }

    /// One paged `netstack` broker read: which request a page issues and
    /// how its record bytes decode.
    trait NetstackPage {
        /// The decoded record type.
        type Record;
        /// The record's fixed wire length.
        const RECORD_LEN: usize;
        /// Build the request frame for one page window. Takes `&self` so a
        /// page can carry per-query parameters (the rates page's window).
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest;
        /// Decode one record, failing closed on malformed bytes.
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno>;
    }

    /// The interface-facts page.
    struct NetstackFactsPage;
    impl NetstackPage for NetstackFactsPage {
        type Record = NetInterfaceFactsRecord;
        const RECORD_LEN: usize = NetInterfaceFactsRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::InterfaceFacts { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetInterfaceFactsRecord::from_bytes(chunk)
        }
    }

    /// The interface-state page.
    struct NetstackStatePage;
    impl NetstackPage for NetstackStatePage {
        type Record = NetInterfaceStateRecord;
        const RECORD_LEN: usize = NetInterfaceStateRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::InterfaceState { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetInterfaceStateRecord::from_bytes(chunk)
        }
    }

    /// The interface-counters page.
    struct NetstackCountersPage;
    impl NetstackPage for NetstackCountersPage {
        type Record = NetInterfaceCountersRecord;
        const RECORD_LEN: usize = NetInterfaceCountersRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::InterfaceCounters { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetInterfaceCountersRecord::from_bytes(chunk)
        }
    }

    /// The interface-rates page, carrying the caller's averaging window.
    struct NetstackRatesPage {
        window: Duration64,
    }
    impl NetstackPage for NetstackRatesPage {
        type Record = NetInterfaceRatesRecord;
        const RECORD_LEN: usize = NetInterfaceRatesRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::InterfaceRates {
                offset,
                limit,
                window: self.window,
            }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetInterfaceRatesRecord::from_bytes(chunk)
        }
    }

    /// The socket-listing page.
    struct NetstackSocketsPage;
    impl NetstackPage for NetstackSocketsPage {
        type Record = NetSocketRecord;
        const RECORD_LEN: usize = NetSocketRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::Sockets { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetSocketRecord::from_bytes(chunk)
        }
    }

    /// The bond-members page.
    struct NetstackBondMembersPage;
    impl NetstackPage for NetstackBondMembersPage {
        type Record = NetBondMemberRecord;
        const RECORD_LEN: usize = NetBondMemberRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::BondMembers { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetBondMemberRecord::from_bytes(chunk)
        }
    }

    /// The neighbour-cache page.
    struct NetstackNeighborsPage;
    impl NetstackPage for NetstackNeighborsPage {
        type Record = NetNeighborRecord;
        const RECORD_LEN: usize = NetNeighborRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::Neighbors { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetNeighborRecord::from_bytes(chunk)
        }
    }

    /// The routes page.
    struct NetstackRoutesPage;
    impl NetstackPage for NetstackRoutesPage {
        type Record = NetRouteRecord;
        const RECORD_LEN: usize = NetRouteRecord::WIRE_LEN;
        fn request(&self, offset: u32, limit: u16) -> NetstackRequest {
            NetstackRequest::Routes { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetRouteRecord::from_bytes(chunk)
        }
    }

    /// The resolver-servers page. The set is small and closed, so the
    /// request carries no page window (the stack answers it whole); the
    /// generic pager still terminates after the single short page.
    struct NetstackResolverServersPage;
    impl NetstackPage for NetstackResolverServersPage {
        type Record = NetServerAddr;
        const RECORD_LEN: usize = NetServerAddr::WIRE_LEN;
        fn request(&self, _offset: u32, _limit: u16) -> NetstackRequest {
            NetstackRequest::ResolverServers
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetServerAddr::from_bytes(chunk)
        }
    }

    /// The time-servers page: the same closed-set shape as the resolver
    /// page, over the stack's own DHCP-learned set.
    struct NetstackTimeServersPage;
    impl NetstackPage for NetstackTimeServersPage {
        type Record = NetServerAddr;
        const RECORD_LEN: usize = NetServerAddr::WIRE_LEN;
        fn request(&self, _offset: u32, _limit: u16) -> NetstackRequest {
            NetstackRequest::TimeServers
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            NetServerAddr::from_bytes(chunk)
        }
    }

    /// Page one `netstack` broker read to completion over the reserved
    /// endpoint. The service gates these reads on the caller's
    /// `CAP_SYSINFO_INTROSPECT` — this broker's own privileged grant —
    /// and the per-client `CAP_SYSINFO_HW`/`CAP_SYSINFO_GLOBAL`
    /// narrowing already happened in the dispatcher before this runs. A
    /// system without a running `netstack` fails closed with the
    /// transport's typed error, never a fabricated empty table.
    fn page_netstack<P: NetstackPage>(
        page: &P,
        most_bytes: usize,
    ) -> Result<Vec<P::Record>, Errno> {
        let mut reply = [0u8; NETSTACK_MAX_REPLY];
        page_peer(
            P::RECORD_LEN,
            NETSTACK_LIST_LIMIT_MAX,
            most_bytes,
            &mut reply,
            |offset, reply| {
                let request = page.request(offset, NETSTACK_LIST_LIMIT_MAX);
                forward(NETSTACK_ENDPOINT, &request.to_le_bytes(), reply)
            },
            P::decode,
        )
    }

    /// How long a forwarded read waits on the service that owns its answer:
    /// half the bound its own client waits, so the client hears that
    /// service's silence as a refusal rather than timing out itself.
    const FORWARD_WITHIN_NS: u64 = tairix_abi::sysinfo::ANSWER_WITHIN_NS / 2;

    /// Ask `endpoint`, the service that owns a forwarded answer, within
    /// [`FORWARD_WITHIN_NS`]: a stalled service costs that one reading, never
    /// the loop every other client is answered from.
    fn forward(endpoint: u64, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        tairix_rt::call_within(endpoint, request, reply, FORWARD_WITHIN_NS)
    }

    /// The audio service, reached by [`forward`]: a listing only, so it opens
    /// no stream and parks on no notify mailbox.
    struct ForwardedAudio;

    impl tairix_audio::stream::AudioTransport for ForwardedAudio {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            forward(tairix_abi::audio::AUDIO_ENDPOINT, request, reply)
        }

        fn wait_notify(&mut self, _mailbox: u64, _out: &mut [u8]) -> Result<usize, Errno> {
            Err(Errno::NotSupported)
        }

        fn try_notify(&mut self, _mailbox: u64, _out: &mut [u8]) -> Result<Option<usize>, Errno> {
            Err(Errno::NotSupported)
        }
    }

    /// The wireless service, reached by [`forward`]; it admits the broker to
    /// read.
    struct ForwardedWlan;

    impl tairix_wlanclient::Transport for ForwardedWlan {
        fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
            forward(tairix_abi::wlan::WLAN_ENDPOINT, request, reply)
        }
    }

    /// Read the graphics devices' statistics from the display service.
    ///
    /// One call, because one display service drives one device and answers
    /// about the device it drives; the vector is the shape the paged query
    /// serves rather than a list this reader assembles.
    ///
    /// A machine with no display service — headless, or a display node that
    /// found no driver — fails closed with the transport's typed error,
    /// exactly as an absent `netstack` or array composer does. It is not
    /// reported as an empty list: "none" would be a claim about the hardware,
    /// and the hardware tree is what answers that. A short or oversized reply
    /// is refused rather than zero-filled.
    fn read_graphics_devices() -> Result<Vec<DisplayStats>, Errno> {
        let mut reply = [0u8; DISPLAY_STATS_REPLY_LEN];
        let request = DisplayRequest::QueryStats.to_le_bytes();
        let n = forward(DISPLAY_ENDPOINT, &request, &mut reply)?;
        if n != DISPLAY_STATS_REPLY_LEN {
            return Err(Errno::BadMagic);
        }
        let mut devices = Vec::new();
        devices
            .try_reserve_exact(1)
            .map_err(|_| Errno::OutOfMemory)?;
        devices.push(decode_stats_reply(&reply)?);
        Ok(devices)
    }

    /// Read the stack-wide connection-defence counters from `netstack`.
    ///
    /// A sibling of [`page_netstack`] rather than a use of it: the reply is
    /// one fixed record, not the count-plus-records page every listing read
    /// returns, so there is no paging loop and nothing to abstract over. A
    /// short or oversized reply is refused rather than zero-filled, and a
    /// system without a running `netstack` fails closed with the
    /// transport's typed error.
    fn read_netstack_defence() -> Result<NetStackDefenceCounters, Errno> {
        let mut reply = [0u8; NETSTACK_MAX_REPLY];
        let request = NetstackRequest::StackDefence.to_le_bytes();
        let n = forward(NETSTACK_ENDPOINT, &request, &mut reply)?;
        if n != NetStackDefenceCounters::WIRE_LEN {
            return Err(Errno::BadMagic);
        }
        NetStackDefenceCounters::from_bytes(&reply[..n])
    }

    /// One paged RAID composer control read: which operation a page issues
    /// and how its record bytes decode.
    ///
    /// A sibling of [`NetstackPage`]/[`page_netstack`] for a different
    /// control protocol rather than a reuse of it: the composer's
    /// [`RaidControlOp::encode`] writes a variable-length frame into a
    /// caller-supplied buffer and returns the length written, while
    /// `netstack`'s [`NetstackRequest::to_le_bytes`] returns a fixed-size
    /// array — the two request shapes do not share a signature to abstract
    /// over — and the endpoint and reply-size bound each protocol enforces
    /// also differ. The paging shape (offset/limit, page until short) is
    /// identical, which is exactly why this trait and [`page_raid`] mirror
    /// [`NetstackPage`]/[`page_netstack`] structurally rather than each
    /// query inventing its own loop.
    trait RaidPage {
        /// The decoded record type.
        type Record;
        /// The record's fixed wire length.
        const RECORD_LEN: usize;
        /// Build the control operation for one page window.
        fn op(&self, offset: u32, limit: u16) -> RaidControlOp;
        /// Decode one record, failing closed on malformed bytes.
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno>;
    }

    /// The live-arrays page.
    struct RaidArraysPage;
    impl RaidPage for RaidArraysPage {
        type Record = RaidArrayRecord;
        const RECORD_LEN: usize = RaidArrayRecord::WIRE_LEN;
        fn op(&self, offset: u32, limit: u16) -> RaidControlOp {
            RaidControlOp::ListArrays { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            RaidArrayRecord::from_bytes(chunk)
        }
    }

    /// The device-list page (array members and unaffiliated candidates
    /// alike).
    struct RaidMembersPage;
    impl RaidPage for RaidMembersPage {
        type Record = RaidMemberRecord;
        const RECORD_LEN: usize = RaidMemberRecord::WIRE_LEN;
        fn op(&self, offset: u32, limit: u16) -> RaidControlOp {
            RaidControlOp::ListMembers { offset, limit }
        }
        fn decode(chunk: &[u8]) -> Result<Self::Record, Errno> {
            RaidMemberRecord::from_bytes(chunk)
        }
    }

    /// Page one RAID composer control read to completion over the reserved
    /// [`RAID_CONTROL_ENDPOINT`]. The per-client `CAP_SYSINFO_HW` gate
    /// already passed in the dispatcher before this runs. A machine with no
    /// running array composer fails closed with the transport's typed
    /// error, never a fabricated empty table.
    fn page_raid<P: RaidPage>(page: &P, most_bytes: usize) -> Result<Vec<P::Record>, Errno> {
        let mut request = [0u8; RAID_CONTROL_MAX_REQUEST];
        let mut reply = [0u8; RAID_CONTROL_MAX_REPLY];
        page_peer(
            P::RECORD_LEN,
            RAID_LIST_LIMIT_MAX,
            most_bytes,
            &mut reply,
            |offset, reply| {
                let request_len = page.op(offset, RAID_LIST_LIMIT_MAX).encode(&mut request)?;
                forward(RAID_CONTROL_ENDPOINT, &request[..request_len], reply)
            },
            P::decode,
        )
    }

    /// Bind the endpoint and serve requests for the life of the service.
    ///
    /// The endpoint is unrestricted-sender (empty `send_caps`), so any process
    /// may post — per-query scoping is enforced by the dispatcher against each
    /// caller's attested origin, not by the transport. `recv_caps` is empty:
    /// endpoint ownership already restricts receive to this task.
    fn main() -> i32 {
        let empty = CapabilitySet::empty();
        let bound = tairix_rt::call_create(
            SYSINFO_ENDPOINT,
            &empty,
            &empty,
            SYSINFO_MAX_REQUEST,
            SYSINFO_MAX_REPLY,
            CALLER_DEPTH,
        );
        if bound != 0 {
            tairix_rt::io::write_stderr_line(format_args!(
                "sysinfod: the system-information endpoint could not be bound ({})",
                Errno::from_syscall(bound)
            ));
            return 1;
        }

        // Size the self-report tables from the machine's own installed RAM
        // (`SelfReports::new`'s policy) rather than a hand-picked constant. A machine that cannot even report its own
        // RAM size is not one this service can serve correctly, so this
        // fails closed exactly like the endpoint bind above.
        let total_ram_bytes = match read_scalar(IntrospectDomain::MemoryTotalBytes)
            .and_then(|bytes| MemoryTotal::from_bytes(&bytes))
        {
            Ok(total) => total.total_bytes,
            Err(err) => {
                tairix_rt::io::write_stderr_line(format_args!(
                    "sysinfod: the machine's memory size could not be read ({err})"
                ));
                return 1;
            }
        };
        let mut reports = SelfReports::new(total_ram_bytes);
        let mut walks = Walks::new(total_ram_bytes);

        let source = KernelSysinfoSource {
            most_bytes: list_budget(total_ram_bytes),
            platform: core::cell::OnceCell::new(),
        };
        if tairix_rt::servicenotice::announce_ready().is_err() {
            tairix_rt::io::write_stderr_line(format_args!(
                "sysinfod: the service manager did not record this readiness"
            ));
        }
        let mut request = [0u8; SYSINFO_MAX_REQUEST];
        let mut reply = [0u8; SYSINFO_MAX_REPLY];
        loop {
            let mut ticket: u64 = 0;
            // A transient recv error (e.g. an oversize request left queued)
            // must not kill the server; drop it and continue.
            let Ok(request_len) = tairix_rt::call_recv(SYSINFO_ENDPOINT, &mut request, &mut ticket)
            else {
                continue;
            };

            // Attest the caller. A failure to read the peer origin is
            // fail-closed: reply an error rather than serving an unattested
            // request.
            let caller = match tairix_rt::peer_origin(SYSINFO_ENDPOINT, ticket) {
                Ok(origin) => Caller::new(origin),
                Err(err) => {
                    reply_error(&mut reply, ticket, err);
                    continue;
                }
            };

            // Serve into the framed reply's payload region, then prepend the
            // status word. A dispatcher error becomes an error frame so the
            // client sees the exact refusal (e.g. `PermissionDenied`).
            let mut payload = [0u8; SYSINFO_REPLY_PAYLOAD_MAX];
            match serve(
                &source,
                &caller,
                &mut reports,
                &mut walks,
                &LogSink,
                &request[..request_len],
                &mut payload,
            ) {
                Ok(len) => match encode_reply_ok(&payload[..len], &mut reply) {
                    Ok(total) => {
                        let _ = tairix_rt::call_reply(SYSINFO_ENDPOINT, ticket, &reply[..total]);
                    }
                    Err(err) => reply_error(&mut reply, ticket, err),
                },
                Err(err) => reply_error(&mut reply, ticket, err),
            }
        }
    }

    /// Answer `ticket` with a framed error reply. A failure to even frame the
    /// error is dropped: the client's `ipc_call` then observes a truncated
    /// reply and fails closed on decode.
    fn reply_error(reply: &mut [u8], ticket: u64, err: Errno) {
        if let Ok(total) = encode_reply_err(err, reply) {
            let _ = tairix_rt::call_reply(SYSINFO_ENDPOINT, ticket, &reply[..total]);
        }
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// Whenever the real freestanding `tairix-rt` `_start` path is not compiled —
// on the host (`cargo build --workspace`, clippy, fmt), or for a
// `program`-less build of this crate — this inert `main` keeps the crate
// building under the host tooling. It performs no I/O.
#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
