//! Stable TAIRiX user/kernel ABI types.
//!
//! This crate is the single source of truth for the binary interface between
//! the kernel and user space. Every public item is `#[repr(C)]` (or
//! `#[repr(transparent)]` over a `#[repr(C)]` type) with an explicit primitive
//! representation. [`ABI_VERSION_V1`] changes in place until the first
//! release, when it freezes and new behaviour ships as `abi-v2`.
//!
//! The crate is `no_std`, has no transitive dependencies, and performs no
//! allocation. Encoding and decoding helpers operate exclusively on borrowed
//! byte slices so that they can run inside the kernel, inside a freestanding
//! driver, and inside a WebAssembly userland binary unchanged.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

pub mod account;
pub mod appdata_ipc;
pub mod appinfo;
pub mod audio;
pub mod blkio;
pub mod boot;
pub mod bounded_text;
pub mod capability;
pub mod cpufeatures;
pub mod cpufreq;
pub mod desktop;
pub mod discovery_ipc;
pub mod discovery_policy;
pub mod display_ipc;
pub mod driver;
pub mod driver_store;
pub mod elevate;
pub mod error;
pub mod field;
pub mod filelock;
pub mod font_ipc;
pub mod fs;
pub mod fsserve;
pub mod gpu;
pub(crate) mod hex;
pub mod home;
pub mod hwlink;
pub mod hwtree;
pub mod imageattach;
pub mod input;
pub mod ipc;
pub mod latency;
pub(crate) mod le;
pub mod lease;
pub mod log;
pub mod log_ingress;
pub mod mailbox_ipc;
pub mod manifest;
pub mod memory;
pub mod net;
pub mod net_ipc;
pub mod netattach;
pub mod netshare_ipc;
pub mod nospec;
pub mod notice;
pub mod notify_ipc;
pub mod ntlm;
pub mod origin;
pub mod pinboard_ipc;
pub mod power;
pub mod process;
pub mod raid;
pub mod raid_admin;
pub mod raid_ipc;
pub mod random;
pub mod recorder_ipc;
pub mod reply;
pub mod rlimit;
pub mod rtc_ipc;
pub mod rxe;
pub mod saver;
pub mod saver_ipc;
pub mod seat;
pub mod secret;
pub mod service;
pub mod service_control;
pub mod session_ipc;
pub mod settings_ipc;
pub mod sound_cue;
pub mod stdinfo;
pub mod switchboard_ipc;
pub mod syscall;
pub mod syscalls;
pub mod sysinfo;
pub mod system_account;
pub mod terminal;
pub mod thermal_ipc;
pub mod time;
pub mod touch;
pub mod usb_urb;
pub mod users_admin;
pub mod volume;
pub mod waitset;
pub mod window_ipc;
pub mod wlan;
pub mod zone;

#[cfg(feature = "test-util")]
pub use appinfo::manifest_header;
pub use appinfo::{
    body_len as appinfo_body_len, browse_type_at, digest_bundle_contents, in_user_saver_store,
    is_user_saver_bundle, mime_type_at, publish_type_at, read_saver_options, resolve_library,
    saver_option_at, service_type_entry, user_saver_home, validate_bundle_id,
    validate_bundle_layout, validate_saver_options, AppInfoHeader, BodyCounts as AppInfoBodyCounts,
    BundleEntry, BundleFileDigest, BundleId, BundleLayoutError, LibraryCategory, LibraryError,
    LibraryScope, ProgramKind, PublisherBinding, PublisherId, APPINFO_FLAGS_SAVER,
    APPINFO_FLAGS_SAVER_FEEDS, APPINFO_FLAGS_SAVER_OWN, APPINFO_FLAG_DOCUMENT_WRITE,
    APPINFO_FLAG_FEED_KEEP, APPINFO_FLAG_FEED_MACHINE, APPINFO_FLAG_FEED_SLIDES,
    APPINFO_FLAG_HOSTS_DESKTOP, APPINFO_FLAG_MASK, APPINFO_FLAG_MULTI_INSTANCE,
    APPINFO_FLAG_NO_ICON_BAR, APPINFO_FLAG_SAVER_LARGE_MEMORY, APPINFO_FLAG_SAVER_PARALLEL,
    APPINFO_MAGIC, APPINFO_MAX_BROWSE, APPINFO_MAX_CAPABILITIES, APPINFO_MAX_MIME,
    APPINFO_MAX_PUBLISH, APPINFO_WIRE_MAX, BUNDLE_AUTHOR_MAX, BUNDLE_CONTENT_DIGEST_MAGIC,
    BUNDLE_ID_MAX, BUNDLE_NAME_MAX, BUNDLE_PURPOSE_MAX, BUNDLE_SUFFIX, BUNDLE_TITLE_MAX,
    BUNDLE_VERSION_MAX, DATETIME_RUN_PATH, DESKTOP_RUN_PATH, DOCUMENTS_FOLDER_MAX, FILES_RUN_PATH,
    GRAPHICAL_LOGIN_PROGRAMS, GREETER_RUN_PATH, HOME_APPLICATION_STORE_DIR, HOME_COMMAND_STORE_DIR,
    HOME_SCREENSAVER_STORE_DIR, LIBRARY_ICON_MAX, MIME_ENTRY_LEN, MIME_TYPE_MAX,
    PUBLISHER_CERT_CONTEXT, PUBLISHER_CERT_MESSAGE_LEN, PUBLISHER_ID_CONTEXT, PUBLISHER_ID_LEN,
    PUBLISHER_ID_PREIMAGE_LEN, SERVICE_TYPE_ENTRY_LEN, SETTINGS_RUN_PATH, SWITCHBOARD_RUN_PATH,
    SYSTEM_APPLICATION_STORE, SYSTEM_COMMAND_STORE, SYSTEM_COMPONENT_STORE, SYSTEM_LIBRARIES_DIR,
    SYSTEM_SCREENSAVER_STORE, SYSTEM_SERVICE_STORE,
};
pub use boot::{
    Arch, BootFacts, BootId, BootSession, CpuName, BOOT_FACTS_WIRE_LEN, BOOT_ID_HEX_LEN,
    BOOT_ID_LEN, CPU_NAME_LEN,
};
pub use capability::{CapabilityId, CapabilityQuery, CAPABILITY_ID_MAX};
pub use driver::filesystem::NodeTimes;
pub use driver::{
    decode_bind_keys, BufferClass, Delay, DriverBindKey, DriverError, DriverHandle, DriverHost,
    DriverImage, DriverKind, DriverManifest, DriverRegisterReply, MmioMapError, MmioMapper,
    MsiMessage, MsixBus, PciBus, PortIo, PortIo8, PortValue, PortWidth, RegisterBlock,
    RegisterWindow, VirtioMmioBus, VirtioPciBus, WindowError, CLASS_BIND_PRIORITY,
    DRIVER_MANIFEST_MAGIC, DRIVER_MANIFEST_MAX_BIND_KEYS, DRIVER_MANIFEST_MAX_CAPABILITIES,
    DRIVER_REGISTER_REPLY_MAGIC, DRIVER_REGISTER_STATUS_OK, DRIVER_SIGNATURE_LEN,
    DRIVER_SIGNER_PUBKEY_LEN, EXACT_BIND_PRIORITY, VIRTIO_PCI_CFG_COMMON, VIRTIO_PCI_CFG_DEVICE,
    VIRTIO_PCI_CFG_ISR, VIRTIO_PCI_CFG_NOTIFY, VIRTIO_PCI_CFG_PCI, VIRTIO_PCI_VENDOR_ID,
};
pub use error::Errno;
pub use field::{
    decode_named_field, encode_list, encode_named_field, reserved_prefix, Decimal, FieldList,
    FieldListIter, FieldName, FieldValue, IpAddr, MacAddr, ScalarType, ToFieldValue, Uuid,
    FIELD_BYTES_MAX, FIELD_LIST_MAX, FIELD_NAME_MAX, FIELD_STR_MAX, IPV4_LEN, IPV6_LEN,
    NAMED_FIELD_KEY_PREFIX_LEN, RESERVED_PREFIXES, UUID_LEN,
};
pub use filelock::{LockConflict, LockFlags, LockMode, LockRange, LOCK_LEN_TO_END};
pub use fs::{
    stored_root_entries, Access, AtFlags, DirChange, DirChangeBatch, DirChanges, DirEntry,
    DirWatchStatus, FileId, FileKind, FileStat, LinkFlags, NodeExpect, OpenFlags, PathAt,
    ReaddirFrom, RealpathMode, RenameFlags, SeekRegion, StampChange, TimesChange, TimesKept,
    UnlinkFlags, DIR_WATCH_LATENCY_MAX_NS, FD_CWD, FS_ATTR_KEY_MAX, FS_ATTR_VALUE_MAX,
    FS_GROUP_EXEC_BIT, FS_INITIAL_UMASK, FS_IO_MAX, FS_LINK_MODE, FS_MODE_MASK, FS_NAME_MAX,
    FS_NEW_DIR_MODE, FS_NEW_FILE_MODE, FS_OWNER_UNCHANGED, FS_PATH_MAX, FS_PERMISSION_BITS,
    FS_SETGID_BIT, FS_SETUID_BIT, FS_STICKY_BIT, FS_SYMLINK_MAX, FS_UMASK_BITS, FS_UMASK_QUERY,
    READDIR_BATCH_MAX, ROOT_VIEW, STORAGE_CATALOG,
};
pub use hwtree::{
    dma_carve_window, snapshot_nodes, DmaCoherence, HwDeviceClass, HwMatchKey, HwMatchKind, HwNode,
    HwProperty, HwRemoveFlags, HwResource, HwResourceKind, HwSelfNode, HwTreeHeader, HwTreeNodes,
    IommuGroup, IommuReservedWindow, IommuStreams, IrqGate, MsiAllocation, ReservedAccess,
    ShareTerms, HWTREE_VERSION_V1, HW_COMPATIBLE_MAX, HW_NODE_HEADER_LEN, HW_NODE_MAX_MATCH_KEYS,
    HW_NODE_MAX_RESOURCES, HW_NODE_ROOT, HW_NODE_ROOT_ID, HW_VIRTUAL_BUS_COMPATIBLE,
    SIMPLE_FRAMEBUFFER_COMPATIBLE, WINDOW_NAME_MAX,
};
pub use input::{
    KeyEdge, KeyInput, KeyValue, Modifiers, NamedKeyCode, PhysicalKey, PointerButtonCode,
    PointerInput, TimedPointer, BUTTON_NONE, KEY_CLASS_CHAR, KEY_CLASS_NAMED, KEY_CLASS_NONE,
    KEY_EDGE_MAGIC, KEY_INPUT_MAGIC, KIND_KEY_PRESSED, KIND_KEY_RELEASED, KIND_MOVED_BY,
    KIND_PRESSED, KIND_RELEASED, KIND_SCROLLED, MOD_ALT, MOD_CTRL, MOD_MASK, MOD_META, MOD_SHIFT,
    POINTER_EDGE_UNTIMED, POINTER_INPUT_MAGIC,
};
pub use ipc::{
    CallRecvFlags, IpcMessageHeader, PortName, IPC_MESSAGE_HEADER_MAGIC, PORT_NAME_MAX_LEN,
};
pub use lease::{LeaseBreakRecord, LeaseLevel, LeaseRoom, LeaseStatus, LEASE_BREAK_NS};
pub use log::{
    decode_record as decode_log_record, encode_record as encode_log_record, LogFieldIter,
    LogRecordRef, LOG_FIELDS_MAX, LOG_FIELDS_PAYLOAD_MAX, LOG_FIELD_KEY_MAX, LOG_FIELD_TEXT_MAX,
    LOG_FIELD_VALUE_MAX, LOG_LEVEL_MAX, LOG_MESSAGE_MAX, LOG_RECORD_HEADER_LEN, LOG_RECORD_MAX,
};
pub use log_ingress::{
    decode_reply as decode_log_ingress_reply, encode_reply as encode_log_ingress_reply,
    encode_request as encode_log_ingress_request, LogIngressFieldIter, LogIngressFields,
    LogIngressRequest, LOG_INGRESS_COMPONENT_MAX, LOG_INGRESS_ENDPOINT, LOG_INGRESS_EVENT_ID_MAX,
    LOG_INGRESS_MAX_DATA_FIELDS, LOG_INGRESS_MAX_REQUEST, LOG_INGRESS_MESSAGE_MAX,
    LOG_INGRESS_REPLY_LEN, LOG_INGRESS_REQUESTED_SOURCE_MAX, LOG_INGRESS_REQUEST_MAGIC,
    LOG_INGRESS_SUBSYSTEM_MAX, LOG_INGRESS_TAG_MAX,
};
pub use manifest::{
    decode_capability_ids, ManifestHeader, MANIFEST_MAGIC, MANIFEST_MAX_CAPABILITIES,
};
pub use memory::{
    memory_class_from_name, MapFlags, MemoryClass, MAP_FLOOR, MEMORY_CLASS_COUNT,
    MEMORY_CLASS_NAMES, PAGE_SHIFT, PAGE_SIZE,
};
pub use net::{
    decode_bind_reply, decode_socket_reply, encode_bind_reply, encode_socket_reply, ShutdownHow,
    SocketAddr, SocketDatagram, SocketId, SocketRequest, SocketType, NETSTACK_SOCKET_ENDPOINT,
    SOCKET_BIND_REPLY_LEN, SOCKET_DATAGRAM_MAGIC, SOCKET_MAX_DATAGRAM, SOCKET_MAX_REPLY,
    SOCKET_OPEN_REPLY_LEN, SOCKET_REQUEST_MAGIC, SOCKET_VERSION_V1,
};
pub use notice::{Notice, NoticeTopic, NOTICE_PAYLOAD_MAX};
pub use origin::{
    AppIdentity, CapabilitySummary, Origin, ProcId, TrustDomain, CAPABILITY_SUMMARY_LEN,
    ORIGIN_CONSOLE_NONE, ORIGIN_WIRE_LEN, PROC_ID_HEX_LEN, PROC_ID_LEN,
};
pub use power::PowerAction;
pub use process::{
    encoded_len as process_start_encoded_len, load_failure_reason, load_failure_status,
    write_into as process_start_write_into, DescriptorTable, FdWire, HeapRegion, PeerWatchOp,
    ProcessStart, ProcessStartHeader, Reap, SchedPriority, Signal, SignalIntakeOp, SpawnAttach,
    SpawnLimits, SpawnSession, StartFacts, StreamMode, StringSlot, WaitStatus, WaitStatusRecord,
    CONSOLE_INDEX_MAX, CONSOLE_INHERIT, DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG,
    ENV_SHOWN_NAME, FAULT_EXIT_STATUS, FD_WIRE_KIND_CLOSED, FD_WIRE_KIND_HANDLE,
    FD_WIRE_KIND_INHERIT, FD_WIRE_KIND_INHERIT_SLOT, LOAD_FAILURE_STATUS_BASE, LOAD_MALFORMED,
    LOAD_NOT_FOUND, LOAD_OOM, LOAD_UNVERIFIED, MEMORY_BOUND_EXIT_STATUS, OOM_EXIT_STATUS,
    OPEN_TARGETS_ROLE_ARG, PID_MAX, PROCESS_START_MAGIC, PROCESS_START_MAX_STRINGS,
    PROCESS_START_MAX_STRING_LEN, PROCESS_START_MAX_TOTAL_LEN, SPAWN_ATTACH_LEN,
    SPAWN_ATTACH_VERSION, SPAWN_FLAGS_ALL, SPAWN_FLAG_DRAWING, SPAWN_FLAG_FOREGROUND,
    SPAWN_FLAG_SANDBOX, SPAWN_FLAG_SEAT, SPAWN_SELF, SPAWN_SESSION_ANCHORED, SPAWN_SESSION_INHERIT,
    SPAWN_SESSION_JOIN, SPAWN_SESSION_NEW, SPAWN_UID_INHERIT, STDERR, STDIN, STDINFO, STDOUT,
    STD_STREAM_COUNT, THREAD_STACK_DEFAULT, WAIT_STATUS_KIND_EXITED, WAIT_STATUS_KIND_STOPPED,
};
pub use raid::{ArrayHealth, MemberState, RaidLevel, SlotDisposition, MAX_PARITY_DATA_MEMBERS};
pub use random::{RandomFlags, RANDOM_REQUEST_MAX_BYTES, RANDOM_RESERVE_DEFAULT_BYTES};
pub use rlimit::{LimitKind, ResourceLimit, RLIMIT_INFINITY};
pub use rxe::{
    kaslr_bias, LoadHeader, LoadImage, NeededLibrary, RxeError, RxePermission, Segment, LIBREF_MAX,
    LOAD_FLAG_PIE, LOAD_MAGIC, LOAD_MAX_NEEDED, LOAD_MAX_SEGMENTS, RXE_PAGE_SIZE, SEG_FLAG_EXEC,
    SEG_FLAG_READ, SEG_FLAG_WRITE,
};
pub use service::{
    ActivationMode, ClassMember, Conditions, Dependencies, LifecycleSignal, Limits, NoticeKind,
    ReadinessKind, ReadyCondition, RestartPolicy, ServiceClass, ServiceEnrolment, ServiceLimit,
    ServiceManifest, ServiceNotice, ServiceStanding, ServiceState, ServiceUnit, SERVICE_CLASS_MAX,
    SERVICE_MANIFEST_MAGIC, SERVICE_MANIFEST_MAX_CONDITIONS, SERVICE_MANIFEST_MAX_DEPENDENCIES,
    SERVICE_MANIFEST_MAX_LIMITS, SERVICE_MANIFEST_MAX_NAME_LEN, SERVICE_NOTICE_MAGIC,
    SERVICE_OVERRIDES_DIR, SERVICE_OVERRIDES_PATH, SERVICE_VERSION_V1,
};
pub use service_control::{
    EnrolOutcome, ServiceControlOp, ServiceControlRequest, ServiceEnrolOp, ServiceEnrolRequest,
    SERVICE_CONTROL_ENDPOINT, SERVICE_CONTROL_MAGIC, SERVICE_CONTROL_VERSION_V1,
    SERVICE_ENROL_ENDPOINT, SERVICE_ENROL_MAGIC,
};
pub use stdinfo::{
    Human, Severity, StdInfoKind, StdInfoRecord, Suggestion, STDINFO_FD, STDINFO_VERSION_CURRENT,
    STDINFO_VERSION_V1,
};
pub use syscall::{
    IrqHandle, SyscallNumber, WaitFlags, CALL_TICKET_NONE, FD_GRANT_PENDING_MAX,
    GRANT_EXTENT_INHERIT, GRANT_FILE_ONLY, GRANT_SUBTREE, RESOURCE_REF_MAX, SHM_GRANT_TO_MAX,
    SYSCALL_TABLE_HASH_LEN, WAIT_PID_ANY,
};
pub use syscalls::{
    encoded_table, i32_from_register, i32_register_is_canonical, i64_from_register, spec_for,
    AbiType, SyscallSpec, ENCODED_TABLE, ENCODED_TABLE_LEN, SYSCALLS, SYSCALL_ENCODED_RECORD_LEN,
    SYSCALL_MAX_ARGS, SYSCALL_NAME_MAX,
};
pub use sysinfo::{
    decode_reply as decode_sysinfo_reply, encode_reply_err as encode_sysinfo_reply_err,
    encode_reply_ok as encode_sysinfo_reply_ok, encoded_query_table, reply_page,
    spec_for as sysinfo_spec_for, CpuTimeRecord, GroupDirectoryRecord, IntrospectDomain,
    KernelMemoryStats, LoadAverage, MountAvailability, MountRecord, PageRequest, ProcessRecord,
    ProcessState, ResourceLimitRecord, SelfAccountRecord, SelfAccountText, SysinfoQueryId,
    SysinfoQuerySpec, SysinfoRequestHeader, SystemIdentity, Uptime, UserDirectoryRecord,
    ViewBindingRecord, ENCODED_QUERY_TABLE, ENCODED_QUERY_TABLE_LEN, HOSTNAME_MAX,
    LOAD_FIXED_SHIFT, MACHINE_ID_LEN, MOUNT_FSTYPE_MAX, MOUNT_SOURCE_MAX, MOUNT_TARGET_MAX,
    PROCESS_CPU_NONE, PROCESS_FLAGS_ALL, PROCESS_FLAG_SANDBOXED, PROCESS_NAME_MAX,
    RESOURCE_LIMITS_REPORT_LEN, SYSINFO_ENDPOINT, SYSINFO_MAX_PAYLOAD_LEN, SYSINFO_QUERIES,
    SYSINFO_QUERY_NAME_MAX, SYSINFO_QUERY_RECORD_LEN, SYSINFO_REPLY_PAYLOAD_MAX,
    SYSINFO_REPLY_STATUS_LEN, SYSINFO_REQUEST_MAGIC, SYSINFO_VERSION_CURRENT, SYSINFO_VERSION_V1,
};
pub use terminal::{InputMode, TerminalSize, TERMINAL_SIZE_WIRE_LEN};
pub use time::{
    civil_from_days, coarsen_clock_ns, days_from_civil, days_in_month, is_plausible_wall_time,
    weekday_from_days, CivilTime, Duration64, Time64, WallClockReading, WallTimeState,
    COARSE_CLOCK_GRANULARITY_NS, MAX_TIME_SERVERS, NANOS_PER_SEC, NANOS_PER_SEC_U64, NO_TIMEOUT_NS,
    PLAUSIBLE_FUTURE_SECS, RELEASE_EPOCH_SECS, SECS_PER_DAY,
};
pub use volume::{
    validate_volume_name, DetachMode, VolumeAttachRequest, VolumeDetachRequest, VolumeFsType,
    VOLUME_ATTACH_MAX_LEN, VOLUME_DETACH_LEN, VOLUME_ID_LEN, VOLUME_NAME_MAX,
};
pub use waitset::{WaitSetOp, WaitSourceKind, WAITSET_CHILD_ANY};

/// ABI version tag for the frozen `abi-v1` interface.
///
/// Binaries embed this value in their [`ManifestHeader`] so that a kernel
/// loading them can refuse a manifest produced for a future ABI revision
/// without attempting to interpret its body.
pub const ABI_VERSION_V1: u32 = 1;

/// The one uid and gid no principal is ever given, so a sentinel spelled with
/// it — an owner left unchanged, a uid inherited, a volume no one owns — is
/// never taken for a real one.
pub const UNASSIGNABLE_ID: u32 = u32::MAX;

/// The current ABI version supported by this crate.
///
/// Equal to [`ABI_VERSION_V1`] today; when `abi-v2` is introduced this
/// constant will be re-pointed and `abi-v1` will move to a compatibility
/// submodule rather than mutate in place.
pub const ABI_VERSION_CURRENT: u32 = ABI_VERSION_V1;

/// [`ABI_VERSION_CURRENT`] as the `u16` carried by the wire formats whose
/// version field is two bytes wide (for example [`ipc::IpcMessageHeader`] and
/// [`input::PointerInput`]). Defined once so an encoder never open-codes a
/// truncating `as u16` cast at the call site.
// `ABI_VERSION_V1` is 1 and every supported ABI version fits in a `u16`; the
// narrowing is exact, and a future version that did not fit would be a
// deliberate ABI decision made here, not a silent truncation.
#[allow(clippy::cast_possible_truncation)]
pub const ABI_VERSION_CURRENT_U16: u16 = ABI_VERSION_V1 as u16;

/// Result alias used throughout the ABI surface.
///
/// All fallible ABI helpers return [`Errno`] on failure. The alias exists so
/// that downstream crates do not name `core::result::Result` with two type
/// parameters at every call site.
pub type Result<T> = core::result::Result<T, Errno>;
