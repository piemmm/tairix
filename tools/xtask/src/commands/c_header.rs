//! `cargo xtask c-header` implementation.
//!
//! TAIRiX is written entirely in Rust, but its kernel/user interface
//! (`abi-v1`) is a stable binary contract that programs
//! written in other languages — C in particular — must be able to call.
//! Those programs need a C-language *view* of the ABI: the syscall numbers,
//! the error codes, the capability identifiers, the `#[repr(C)]` types, and a
//! prototype for each syscall entry point.
//!
//! That view is the C development header set. It is **generated** from the one
//! source of truth in `lib/abi` (no duplication — the
//! ABI is versioned and a C surface is a view of the existing definition,
//! never a hand-maintained parallel one). The committed headers live in their
//! own top-level `include/` folder so they can be handed to developers
//! building non-Rust programs without shipping the whole workspace.
//!
//! The surface is split into **one header per `lib/abi` module** under
//! `include/tairix/` (`tairix_error.h`, `tairix_capability.h`,
//! `tairix_time.h`, `tairix_syscall.h`, …) plus the umbrella `tairix_abi.h`
//! (in [`DEFAULT_INCLUDE_DIR`]) that `#include`s them all, so a developer can
//! pull in exactly what they need (`plans/CCOMPAT.md` CC1).
//!
//! Like `abi-check` (`commands/abi_check.rs`), the generator doubles as a
//! drift guard:
//!
//! - `cargo xtask c-header` (no arguments) regenerates every header in memory
//!   and compares each byte for byte with the committed copy, failing closed
//!   on any mismatch. It runs as part of `cargo xtask ci`.
//! - `cargo xtask c-header --write` regenerates the committed copies (reviewed
//!   by diff, exactly like the kernel syscall table the abi-check watches).
//!
//! ## Stable export-symbol convention
//!
//! Each syscall is exposed to C as a function named `tairix_sys_<name>`
//! (for example `tairix_sys_ipc_send`). The names use the short `tairix_` /
//! `TAIRIX_` C-ABI prefix and are namespaced and frozen
//! alongside the rest of `abi-v1`. The future user-space stub crate that
//! issues the actual trap implements each one with an explicit
//! `#[export_name = "tairix_sys_<name>"]` so the Rust compiler does not
//! mangle it; this header is the contract those exports satisfy.

use std::path::Path;

use tairix_abi::account::{
    MAX_DISPLAY_NAME_LEN, MAX_GROUPNAME_LEN, MAX_PASSWORD_LEN, MAX_PATH_LEN,
    MAX_SUPPLEMENTARY_GIDS, MAX_USERNAME_LEN,
};

use tairix_abi::driver::filesystem::WriteRefusal;
use tairix_abi::driver::RegionCaching;
use tairix_abi::field::{
    TAG_BOOL, TAG_BYTES, TAG_CAP, TAG_DECIMAL, TAG_DURATION, TAG_ERROR, TAG_IP, TAG_LIST, TAG_MAC,
    TAG_NULL, TAG_SIGNED, TAG_STR, TAG_TIME, TAG_UNSIGNED, TAG_UUID,
};
use tairix_abi::sysinfo::{VolumeRemovalRecord, SYSINFO_QUERIES};
use tairix_abi::{
    AbiType, AppInfoHeader, BufferClass, BundleEntry, CallRecvFlags, CapabilityId, DirChange,
    DirChangeBatch, DirEntry, DirWatchStatus, DriverBindKey, DriverError, DriverHandle, DriverKind,
    DriverManifest, DriverRegisterReply, Duration64, Errno, GroupDirectoryRecord, HwDeviceClass,
    HwMatchKey, HwMatchKind, HwNode, HwProperty, HwResource, HwResourceKind, IpcMessageHeader,
    KernelMemoryStats, KeyEdge, KeyInput, LibraryCategory, LibraryScope, LimitKind, LinkFlags,
    LoadAverage, LoadHeader, ManifestHeader, MapFlags, MountAvailability, MountRecord,
    NamedKeyCode, NeededLibrary, NoticeTopic, OpenFlags, PageRequest, PeerWatchOp, PhysicalKey,
    PointerButtonCode, PointerInput, PortName, PowerAction, ProcessRecord, ProcessStartHeader,
    ProcessState, RandomFlags, ReaddirFrom, RealpathMode, RenameFlags, ResourceLimit,
    ResourceLimitRecord, RxePermission, SchedPriority, SeekRegion, Segment, SelfAccountRecord,
    Severity, Signal, SignalIntakeOp, StdInfoKind, StringSlot, SysinfoQueryId,
    SysinfoRequestHeader, SystemIdentity, Time64, UnlinkFlags, Uptime, UserDirectoryRecord,
    ViewBindingRecord, WaitFlags, WaitSetOp, WaitSourceKind, ABI_VERSION_V1, APPINFO_MAGIC,
    APPINFO_MAX_BROWSE, APPINFO_MAX_CAPABILITIES, APPINFO_MAX_MIME, APPINFO_MAX_PUBLISH,
    BUNDLE_AUTHOR_MAX, BUNDLE_ID_MAX, BUNDLE_NAME_MAX, BUNDLE_PURPOSE_MAX, BUNDLE_TITLE_MAX,
    BUNDLE_VERSION_MAX, BUTTON_NONE, CALL_TICKET_NONE, CAPABILITY_ID_MAX,
    COARSE_CLOCK_GRANULARITY_NS, CONSOLE_INHERIT, DIR_WATCH_LATENCY_MAX_NS, DOCUMENTS_FOLDER_MAX,
    DRIVER_MANIFEST_MAGIC, DRIVER_MANIFEST_MAX_BIND_KEYS, DRIVER_MANIFEST_MAX_CAPABILITIES,
    DRIVER_REGISTER_REPLY_MAGIC, DRIVER_REGISTER_STATUS_OK, DRIVER_SIGNATURE_LEN,
    DRIVER_SIGNER_PUBKEY_LEN, ENCODED_QUERY_TABLE_LEN, FS_ATTR_KEY_MAX, FS_ATTR_VALUE_MAX,
    FS_MODE_MASK, FS_UMASK_BITS, FS_UMASK_QUERY, GRANT_EXTENT_INHERIT, GRANT_FILE_ONLY,
    GRANT_SUBTREE, HOSTNAME_MAX, HWTREE_VERSION_V1, HW_COMPATIBLE_MAX, HW_NODE_HEADER_LEN,
    HW_NODE_MAX_MATCH_KEYS, HW_NODE_MAX_RESOURCES, HW_NODE_ROOT, IPC_MESSAGE_HEADER_MAGIC,
    KEY_CLASS_CHAR, KEY_CLASS_NAMED, KEY_CLASS_NONE, KEY_EDGE_MAGIC, KEY_INPUT_MAGIC,
    KIND_KEY_PRESSED, KIND_KEY_RELEASED, KIND_MOVED_BY, KIND_PRESSED, KIND_RELEASED, KIND_SCROLLED,
    LIBRARY_ICON_MAX, LIBREF_MAX, LOAD_FLAG_PIE, LOAD_MAGIC, LOAD_MAX_NEEDED, LOAD_MAX_SEGMENTS,
    LOG_FIELDS_MAX, LOG_FIELDS_PAYLOAD_MAX, LOG_FIELD_KEY_MAX, LOG_FIELD_TEXT_MAX,
    LOG_FIELD_VALUE_MAX, LOG_LEVEL_MAX, LOG_MESSAGE_MAX, LOG_RECORD_HEADER_LEN, LOG_RECORD_MAX,
    MACHINE_ID_LEN, MANIFEST_MAGIC, MANIFEST_MAX_CAPABILITIES, MAP_FLOOR, MEMORY_CLASS_COUNT,
    MIME_ENTRY_LEN, MIME_TYPE_MAX, MOD_ALT, MOD_CTRL, MOD_MASK, MOD_META, MOD_SHIFT,
    MOUNT_FSTYPE_MAX, MOUNT_SOURCE_MAX, MOUNT_TARGET_MAX, NANOS_PER_SEC, NOTICE_PAYLOAD_MAX,
    NO_TIMEOUT_NS, PAGE_SIZE, PLAUSIBLE_FUTURE_SECS, POINTER_EDGE_UNTIMED, POINTER_INPUT_MAGIC,
    PORT_NAME_MAX_LEN, PROCESS_CPU_NONE, PROCESS_FLAG_SANDBOXED, PROCESS_NAME_MAX,
    PROCESS_START_MAGIC, PROCESS_START_MAX_STRINGS, PROCESS_START_MAX_STRING_LEN,
    PROCESS_START_MAX_TOTAL_LEN, RANDOM_REQUEST_MAX_BYTES, RANDOM_RESERVE_DEFAULT_BYTES,
    READDIR_BATCH_MAX, RELEASE_EPOCH_SECS, RESOURCE_LIMITS_REPORT_LEN, RLIMIT_INFINITY,
    RXE_PAGE_SIZE, SEG_FLAG_EXEC, SEG_FLAG_READ, SEG_FLAG_WRITE, SERVICE_TYPE_ENTRY_LEN,
    SPAWN_UID_INHERIT, STDINFO_FD, STDINFO_VERSION_CURRENT, STDINFO_VERSION_V1, SYSCALLS,
    SYSCALL_MAX_ARGS, SYSCALL_TABLE_HASH_LEN, SYSINFO_MAX_PAYLOAD_LEN, SYSINFO_QUERY_NAME_MAX,
    SYSINFO_QUERY_RECORD_LEN, SYSINFO_REPLY_PAYLOAD_MAX, SYSINFO_REPLY_STATUS_LEN,
    SYSINFO_REQUEST_MAGIC, SYSINFO_VERSION_CURRENT, SYSINFO_VERSION_V1, SYSTEM_LIBRARIES_DIR,
    THREAD_STACK_DEFAULT, VOLUME_ID_LEN, WAITSET_CHILD_ANY,
};

/// Default on-disk location of the generated C ABI header set, relative to
/// the workspace root. The umbrella header is `tairix_abi.h` inside it.
pub const DEFAULT_INCLUDE_DIR: &str = "include/tairix";

/// The `abi-v1` error codes, paired with the `TAIRIX_E_*` suffix each is
/// emitted under.
///
/// The numeric value of every entry is read straight from the
/// [`Errno`] enum, so this table can never disagree with the frozen
/// discriminants: only the C spelling lives here, because
/// Rust offers no way to enumerate an enum's variants at run time. The
/// in-module `errno_table_matches_the_frozen_enum` test pins the dense
/// `1..=N` numbering *and* that no `Errno` discriminant exists past the last
/// entry, so a newly appended variant fails the test instead of being
/// silently dropped from the C view.
const ERRNO_NAMES: &[(&str, Errno)] = &[
    ("BUFFER_TOO_SMALL", Errno::BufferTooSmall),
    ("BAD_ALIGNMENT", Errno::BadAlignment),
    ("BAD_MAGIC", Errno::BadMagic),
    ("LENGTH_OUT_OF_RANGE", Errno::LengthOutOfRange),
    ("OUT_OF_RANGE", Errno::OutOfRange),
    ("PERMISSION_DENIED", Errno::PermissionDenied),
    ("NOT_FOUND", Errno::NotFound),
    ("DELEGATION_WIDEN", Errno::DelegationWiden),
    ("SIGNATURE_INVALID", Errno::SignatureInvalid),
    ("ABI_VERSION_UNSUPPORTED", Errno::AbiVersionUnsupported),
    ("MESSAGE_TOO_LARGE", Errno::MessageTooLarge),
    ("NOT_IMPLEMENTED", Errno::NotImplemented),
    ("TIMED_OUT", Errno::TimedOut),
    ("TIMESTAMP_OUT_OF_RANGE", Errno::TimestampOutOfRange),
    ("NO_SPACE", Errno::NoSpace),
    ("ENTROPY_NOT_READY", Errno::EntropyNotReady),
    ("ALREADY_EXISTS", Errno::AlreadyExists),
    ("BAD_ADDRESS", Errno::BadAddress),
    ("WOULD_BLOCK", Errno::WouldBlock),
    ("OUT_OF_MEMORY", Errno::OutOfMemory),
    ("CROSS_VOLUME", Errno::CrossVolume),
    ("NOT_A_DIRECTORY", Errno::NotADirectory),
    ("NOT_EMPTY", Errno::NotEmpty),
    ("SEAT_BUSY", Errno::SeatBusy),
    ("SEAT_NOT_OWNER", Errno::SeatNotOwner),
    ("SEAT_REVOKED", Errno::SeatRevoked),
    ("NOT_FOREGROUND", Errno::NotForeground),
    ("BROKEN_PIPE", Errno::BrokenPipe),
    ("ENDPOINT_STALLED", Errno::EndpointStalled),
    ("DEVICE_FAULT", Errno::DeviceFault),
    ("NO_DATA", Errno::NoData),
    ("NOT_SUPPORTED", Errno::NotSupported),
    ("INTERRUPTED", Errno::Interrupted),
    ("ADDRESS_IN_USE", Errno::AddressInUse),
    ("ADDRESS_UNAVAILABLE", Errno::AddressUnavailable),
    ("NETWORK_UNREACHABLE", Errno::NetworkUnreachable),
    ("NOT_CONNECTED", Errno::NotConnected),
    ("LIMIT_EXCEEDED", Errno::LimitExceeded),
    ("MEDIUM_ERROR", Errno::MediumError),
    ("DEVICE_OFFLINE", Errno::DeviceOffline),
    ("BUSY", Errno::Busy),
    ("LINK_LOOP", Errno::LinkLoop),
    ("IS_A_DIRECTORY", Errno::IsADirectory),
    ("TOO_MANY_LINKS", Errno::TooManyLinks),
    ("NOT_ATTACHED", Errno::NotAttached),
    ("DEADLOCK", Errno::Deadlock),
    ("STALE", Errno::Stale),
    ("NO_BANDWIDTH", Errno::NoBandwidth),
    ("DECLINED", Errno::Declined),
    ("READ_ONLY", Errno::ReadOnly),
    ("SILENCED", Errno::Silenced),
];

/// The `abi-v1` driver-ABI error codes, paired with the
/// `TAIRIX_DRIVER_ERROR_*` suffix each is emitted under.
///
/// Numbering is read from [`DriverError`] exactly as [`ERRNO_NAMES`] reads
/// it from [`Errno`], and the in-module `driver_error_table_matches_the_enum`
/// test pins the dense `1..=N` numbering *and* that no discriminant exists
/// past the last entry — a newly appended variant fails the test instead of
/// being silently dropped from the C view.
const DRIVER_ERROR_NAMES: &[(&str, DriverError)] = &[
    ("BUFFER_TOO_SMALL", DriverError::BufferTooSmall),
    ("BAD_MAGIC", DriverError::BadMagic),
    (
        "ABI_VERSION_UNSUPPORTED",
        DriverError::AbiVersionUnsupported,
    ),
    ("LENGTH_OUT_OF_RANGE", DriverError::LengthOutOfRange),
    ("OUT_OF_RANGE", DriverError::OutOfRange),
    ("PERMISSION_DENIED", DriverError::PermissionDenied),
    ("NOT_FOUND", DriverError::NotFound),
    ("SIGNATURE_INVALID", DriverError::SignatureInvalid),
    ("UNSUPPORTED", DriverError::Unsupported),
    ("DEVICE_FAULT", DriverError::DeviceFault),
    ("BUSY", DriverError::Busy),
    ("NOT_IMPLEMENTED", DriverError::NotImplemented),
    ("NO_SPACE", DriverError::NoSpace),
    ("SEAT_REVOKED", DriverError::SeatRevoked),
    ("ENDPOINT_STALLED", DriverError::EndpointStalled),
    ("MEDIUM_ERROR", DriverError::MediumError),
    ("DEVICE_OFFLINE", DriverError::DeviceOffline),
    ("TOO_MANY_LINKS", DriverError::TooManyLinks),
    ("ALREADY_EXISTS", DriverError::AlreadyExists),
    ("DIRECTORY_NOT_EMPTY", DriverError::DirectoryNotEmpty),
    ("DIRECTORY_CYCLE", DriverError::DirectoryCycle),
    ("OUT_OF_MEMORY", DriverError::OutOfMemory),
    ("NO_BANDWIDTH", DriverError::NoBandwidth),
    ("STALE", DriverError::Stale),
    ("READ_ONLY", DriverError::ReadOnly),
    ("TIMED_OUT", DriverError::TimedOut),
    ("NOT_READY", DriverError::NotReady),
    ("INTERRUPTED", DriverError::Interrupted),
    ("TRANSFER_CORRUPTED", DriverError::TransferCorrupted),
];

/// One generated C header: its file name (relative to the include directory)
/// and its full text.
pub struct GeneratedHeader {
    /// File name relative to [`DEFAULT_INCLUDE_DIR`], e.g. `tairix_time.h`.
    pub file_name: &'static str,
    /// Complete header text, including its include guard.
    pub body: String,
}

/// The C type a syscall argument or return [`AbiType`] is rendered as in the
/// generated header.
///
/// The widths are fixed by `<stdint.h>` so the header means the same thing on
/// every Tier-1 target. `Len` maps to `uintptr_t` because a byte count is a
/// register-width quantity (it must address the caller's whole address
/// space), and both pointer types to `void *`; this is the only place the
/// Rust→C type mapping is defined.
fn c_type(ty: AbiType) -> &'static str {
    match ty {
        AbiType::Unit => "void",
        // `Errno` is an `i32` discriminant; both render as `int32_t`.
        AbiType::I32 | AbiType::Errno => "int32_t",
        AbiType::I64 => "int64_t",
        AbiType::U32 => "uint32_t",
        AbiType::Cap => "uint16_t",
        // Opaque kernel handles and IPC endpoints are 64-bit values.
        AbiType::U64 | AbiType::IpcEndpoint | AbiType::Handle => "uint64_t",
        AbiType::UserPtr | AbiType::UserPtrOrNull => "void *",
        AbiType::Len => "uintptr_t",
    }
}

/// Render one syscall's C prototype, e.g. `int32_t tairix_sys_ipc_send(...)`.
fn prototype(spec: &tairix_abi::SyscallSpec) -> String {
    let ret = c_type(spec.ret);
    let arg_count = usize::from(spec.arg_count);
    let params = if arg_count == 0 {
        "void".to_string()
    } else {
        let mut parts = Vec::with_capacity(arg_count);
        for (i, ty) in spec.args.iter().take(arg_count).enumerate() {
            parts.push(format!("{} a{i}", c_type(*ty)));
        }
        parts.join(", ")
    };
    format!("{ret} tairix_sys_{}({params});", spec.name)
}

/// Shared `GENERATED FILE` banner for one module header.
///
/// `purpose` is a one-line description of what the header declares.
fn banner(purpose: &str) -> String {
    format!(
        "/*\n\
         * TAIRiX abi-v1 C development header.\n\
         *\n\
         * GENERATED FILE - DO NOT EDIT BY HAND.\n\
         *\n\
         * {purpose}\n\
         *\n\
         * This is part of the C-language view of the TAIRiX kernel/user ABI.\n\
         * It is generated from the single source of truth in `lib/abi` by\n\
         * `cargo xtask c-header --write` and verified on every CI run by\n\
         * `cargo xtask c-header`. Edit `lib/abi` and regenerate; never edit\n\
         * this file directly (AGENTS.md sec.2.2, sec.9).\n\
         */\n\n"
    )
}

/// `tairix_error.h` — the stable `abi-v1` error codes.
fn generate_error() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Stable abi-v1 error codes (Errno discriminants).");
    out.push_str("#ifndef TAIRIX_ERROR_H\n#define TAIRIX_ERROR_H\n\n");
    out.push_str("/* Stable abi-v1 error codes (int32_t). */\n");
    for (name, errno) in ERRNO_NAMES {
        let _ = writeln!(out, "#define TAIRIX_E_{name} {}", errno.as_i32());
    }
    out.push_str("\n#endif /* TAIRIX_ERROR_H */\n");
    out
}

/// `tairix_capability.h` — the capability identifiers.
fn generate_capability() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Capability identifiers (AGENTS.md sec.5.2).");
    out.push_str("#ifndef TAIRIX_CAPABILITY_H\n#define TAIRIX_CAPABILITY_H\n\n");
    out.push_str("#include <stdint.h>\n\n");
    out.push_str(
        "/* Capability identifiers (uint16_t, the canonical CapabilityId width;\n   AGENTS.md sec.5.2). Each id carries its type so call sites need no cast. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CAPABILITY_ID_MAX ((uint16_t){CAPABILITY_ID_MAX}u)"
    );
    for raw in 1..=CAPABILITY_ID_MAX {
        if let Some(name) = CapabilityId::from_raw(raw)
            .ok()
            .and_then(CapabilityId::name)
        {
            let _ = writeln!(out, "#define TAIRIX_{name} ((uint16_t){raw}u)");
        }
    }
    out.push_str("\n#endif /* TAIRIX_CAPABILITY_H */\n");
    out
}

/// `tairix_time.h` — the 64-bit-native time types.
///
/// `tairix_time64_t` / `tairix_duration64_t` mirror the `#[repr(C)]` layout of
/// [`Time64`] / [`Duration64`] (8-byte signed seconds + a 4-byte canonical
/// nanosecond field). Their packed little-endian *wire* size is the separate
/// `*_WIRE_LEN` macro (12 bytes); the in-memory struct is naturally aligned.
fn generate_time() -> String {
    use std::fmt::Write as _;
    let mut out = banner("64-bit-native time types (AGENTS.md sec.21).");
    out.push_str("#ifndef TAIRIX_TIME_H\n#define TAIRIX_TIME_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Nanoseconds in one second; the sub-second field stays in 0..this. */\n");
    let _ = writeln!(out, "#define TAIRIX_NANOS_PER_SEC {NANOS_PER_SEC}u");
    out.push_str(
        "/* Coarse monotonic-clock granularity, ns, for callers without CAP_TIME_HIRES. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_COARSE_CLOCK_GRANULARITY_NS {COARSE_CLOCK_GRANULARITY_NS}ull"
    );
    out.push_str("/* Packed little-endian wire size of each time value, in bytes. */\n");
    let _ = writeln!(out, "#define TAIRIX_TIME64_WIRE_LEN {}u", Time64::WIRE_LEN);
    let _ = writeln!(
        out,
        "#define TAIRIX_DURATION64_WIRE_LEN {}u",
        Duration64::WIRE_LEN
    );
    out.push_str(
        "/* Plausibility window a time source's reading is checked against:\n\
         \x20* this release's epoch, and the width of the window above it.\n\
         \x20* Fixed validation bounds, not capacities. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_RELEASE_EPOCH_SECS INT64_C({RELEASE_EPOCH_SECS})"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_PLAUSIBLE_FUTURE_SECS INT64_C({PLAUSIBLE_FUTURE_SECS})"
    );
    out.push('\n');

    out.push_str(
        "/* Absolute instant: signed seconds since the Unix epoch + canonical nanos. */\n\
         typedef struct tairix_time64 {\n\
         \x20   int64_t secs;\n\
         \x20   uint32_t nanos;\n\
         } tairix_time64_t;\n\n",
    );
    out.push_str(
        "/* Span of time: signed seconds + canonical nanos (companion to tairix_time64). */\n\
         typedef struct tairix_duration64 {\n\
         \x20   int64_t secs;\n\
         \x20   uint32_t nanos;\n\
         } tairix_duration64_t;\n\n",
    );

    out.push_str("#endif /* TAIRIX_TIME_H */\n");
    out
}

/// `tairix_random.h` — the canonical random-number ABI.
///
/// Declares the single defined request flag bit (`TAIRIX_RANDOM_FLAG_*`, read
/// from [`RandomFlags`]) and the byte-count limits of a single request. The
/// flag register is a `uint32_t`; the byte counts are register-width
/// quantities (`uintptr_t`), matching the `Len` mapping in [`c_type`].
fn generate_random() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Canonical random-number ABI (AGENTS.md sec.22).");
    out.push_str("#ifndef TAIRIX_RANDOM_H\n#define TAIRIX_RANDOM_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str(
        "/* Request flags (uint32_t). Every undefined bit is reserved and must be zero. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_RANDOM_FLAG_NON_BLOCKING {:#x}u",
        RandomFlags::NON_BLOCKING.bits()
    );
    out.push('\n');

    out.push_str("/* Default per-CPU random output reserve, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_RANDOM_RESERVE_DEFAULT_BYTES ((uintptr_t){RANDOM_RESERVE_DEFAULT_BYTES}u)"
    );
    out.push_str("/* Maximum number of bytes a single random request may ask for. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_RANDOM_REQUEST_MAX_BYTES ((uintptr_t){RANDOM_REQUEST_MAX_BYTES}u)"
    );
    out.push('\n');

    out.push_str("#endif /* TAIRIX_RANDOM_H */\n");
    out
}

/// `tairix_log.h` — the `log_emit` diagnostic-record ABI.
///
/// Declares the bounds of a `log_emit` record (the wire image
/// `tairix_sys_log_emit` consumes) so a non-Rust program can build one: the
/// highest valid level byte, the message and field-count caps, the per-field
/// key/value caps, the fixed header length, and the maximum encoded size.
/// The byte caps are register-width quantities (`uintptr_t`), matching the
/// `Len` mapping in [`c_type`]; the level cap is a single byte. The wire
/// layout itself is documented inline.
fn generate_log() -> String {
    use std::fmt::Write as _;
    let mut out = banner("log_emit diagnostic-record ABI (AGENTS.md sec.19.4 / sec.20).");
    out.push_str("#ifndef TAIRIX_LOG_H\n#define TAIRIX_LOG_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str(
        "/*\n\
         \x20* Wire layout of a log_emit record (all scalars little-endian):\n\
         \x20*   offset 0: uint8_t  level        (0..=TAIRIX_LOG_LEVEL_MAX)\n\
         \x20*   offset 1: uint8_t  field_count  (<= TAIRIX_LOG_FIELDS_MAX)\n\
         \x20*   offset 2: uint16_t message_len  (<= TAIRIX_LOG_MESSAGE_MAX)\n\
         \x20*   offset 4: uint32_t event_id\n\
         \x20*   offset 8: message bytes (message_len, UTF-8)\n\
         \x20*   then field_count records, each:\n\
         \x20*     uint8_t key_len   (<= TAIRIX_LOG_FIELD_KEY_MAX)\n\
         \x20*     key bytes         (key_len, UTF-8)\n\
         \x20*     a typed field value: a 1-byte TAIRIX_FIELD_TAG_* discriminant\n\
         \x20*       followed by its little-endian payload. The whole encoded\n\
         \x20*       value is <= TAIRIX_LOG_FIELD_VALUE_MAX bytes. Payloads:\n\
         \x20*         NULL: none.  BOOL: 1 byte (0|1).\n\
         \x20*         SIGNED/UNSIGNED: 8 bytes.  TIME/DURATION: 12 bytes.\n\
         \x20*         DECIMAL: int64 mantissa + uint8 scale (9 bytes).\n\
         \x20*         STR/BYTES: uint16 len then len bytes.\n\
         \x20*         UUID: 16 bytes.  MAC: 6 bytes.\n\
         \x20*         IP: uint8 family (4|6) then 4 or 16 bytes.\n\
         \x20*         ERROR: int32.  CAP: uint16.\n\
         \x20*         LIST: uint8 elem-tag, uint16 count, then count payloads.\n\
         \x20*/\n",
    );

    out.push_str("/* Highest valid level byte (the Critical discriminant). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_LEVEL_MAX ((uint8_t){LOG_LEVEL_MAX}u)"
    );
    out.push_str("/* Maximum message length, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_MESSAGE_MAX ((uintptr_t){LOG_MESSAGE_MAX}u)"
    );
    out.push_str("/* Maximum number of structured key/value fields. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_FIELDS_MAX ((uintptr_t){LOG_FIELDS_MAX}u)"
    );
    out.push_str("/* Maximum field key length, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_FIELD_KEY_MAX ((uintptr_t){LOG_FIELD_KEY_MAX}u)"
    );
    out.push_str("/* Maximum encoded field-value length, in bytes (tag + payload). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_FIELD_VALUE_MAX ((uintptr_t){LOG_FIELD_VALUE_MAX}u)"
    );
    out.push_str("/* Maximum length of a STR field's text, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_FIELD_TEXT_MAX ((uintptr_t){LOG_FIELD_TEXT_MAX}u)"
    );
    out.push_str(
        "/* Byte budget for all of a record's encoded fields together: a\n\
         \x20* record whose fields exceed it is refused even when it is within\n\
         \x20* TAIRIX_LOG_FIELDS_MAX. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_FIELDS_PAYLOAD_MAX ((uintptr_t){LOG_FIELDS_PAYLOAD_MAX}u)"
    );
    out.push_str("/* Fixed record header length, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_RECORD_HEADER_LEN ((uintptr_t){LOG_RECORD_HEADER_LEN}u)"
    );
    out.push_str("/* Maximum encoded record length, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOG_RECORD_MAX ((uintptr_t){LOG_RECORD_MAX}u)"
    );
    out.push('\n');

    out.push_str("/* Field-value type tags: the first byte of an encoded field value. */\n");
    for (name, tag) in [
        ("NULL", TAG_NULL),
        ("BOOL", TAG_BOOL),
        ("SIGNED", TAG_SIGNED),
        ("UNSIGNED", TAG_UNSIGNED),
        ("DECIMAL", TAG_DECIMAL),
        ("TIME", TAG_TIME),
        ("DURATION", TAG_DURATION),
        ("STR", TAG_STR),
        ("BYTES", TAG_BYTES),
        ("UUID", TAG_UUID),
        ("IP", TAG_IP),
        ("MAC", TAG_MAC),
        ("ERROR", TAG_ERROR),
        ("CAP", TAG_CAP),
        ("LIST", TAG_LIST),
    ] {
        let _ = writeln!(out, "#define TAIRIX_FIELD_TAG_{name} ((uint8_t){tag}u)");
    }
    out.push('\n');

    out.push_str("#endif /* TAIRIX_LOG_H */\n");
    out
}

/// `tairix_rlimit.h` — the resource-limit ABI.
///
/// Declares the closed [`LimitKind`] discriminants as `TAIRIX_LIMIT_KIND_*`
/// macros, the no-limit sentinel `TAIRIX_RLIMIT_INFINITY`, the wire length, and
/// the `#[repr(C)]` [`ResourceLimit`] pair as a typedef. Every numeric value
/// is read from `lib/abi`; only the C spelling lives here.
fn generate_rlimit() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Resource-limit ABI (AGENTS.md sec.24).");
    out.push_str("#ifndef TAIRIX_RLIMIT_H\n#define TAIRIX_RLIMIT_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* A bound value meaning \"no limit imposed\" (AGENTS.md sec.24.3). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_RLIMIT_INFINITY ((uint64_t){RLIMIT_INFINITY}u)"
    );
    out.push('\n');

    out.push_str(
        "/* Resource kinds a tairix_resource_limit_t can govern (uint32_t; AGENTS.md sec.24.3). */\n",
    );
    for kind in LimitKind::ALL {
        let raw = kind.as_u32();
        let suffix = kind.name().to_ascii_uppercase().replace('-', "_");
        let _ = writeln!(out, "#define TAIRIX_LIMIT_KIND_{suffix} ((uint32_t){raw}u)");
    }
    let _ = writeln!(
        out,
        "#define TAIRIX_LIMIT_KIND_COUNT ((uint32_t){}u)",
        LimitKind::COUNT
    );
    out.push('\n');

    out.push_str(
        "/* Length, in bytes, of the little-endian tairix_resource_limit_t encoding. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_RESOURCE_LIMIT_WIRE_LEN {}u",
        ResourceLimit::WIRE_LEN
    );
    out.push('\n');

    out.push_str("/* A soft/hard resource-limit pair (AGENTS.md sec.24.3). */\n");
    out.push_str(
        "typedef struct tairix_resource_limit {\n\
         \x20   uint64_t soft;\n\
         \x20   uint64_t hard;\n\
         } tairix_resource_limit_t;\n\n",
    );

    out.push_str("#endif /* TAIRIX_RLIMIT_H */\n");
    out
}

/// `tairix_memory.h` — the page granule and the anonymous-memory `mem_map`
/// flag bits (`plans/SPAWN.md` SP5).
///
/// Declares the granule a mapping length rounds up to (`TAIRIX_PAGE_SIZE`), the
/// lowest address a mapping may occupy (`TAIRIX_MAP_FLOOR`) and the single
/// defined `mem_map` flag bit (`TAIRIX_MAP_FLAG_*`, read from [`MapFlags`]).
/// The flag register is a `uint32_t`, matching the `U32` argument the
/// `tairix_sys_mem_map` prototype carries.
fn generate_memory() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Page granule and mem_map flag bits (plans/SPAWN.md SP5).");
    out.push_str("#ifndef TAIRIX_MEMORY_H\n#define TAIRIX_MEMORY_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Page granule: mem_map rounds a mapping length up to this. */\n");
    let _ = writeln!(out, "#define TAIRIX_PAGE_SIZE ((uintptr_t){PAGE_SIZE}u)");
    out.push('\n');

    out.push_str("/* The lowest address a mapping may occupy: a FIXED map below it fails. */\n");
    let _ = writeln!(out, "#define TAIRIX_MAP_FLOOR ((uintptr_t){MAP_FLOOR:#x}u)");
    out.push('\n');

    out.push_str(
        "/* mem_map flags (uint32_t). Every undefined bit is reserved and must be zero. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_MAP_FLAG_FIXED {:#x}u",
        MapFlags::FIXED.bits()
    );
    out.push('\n');

    out.push_str("#endif /* TAIRIX_MEMORY_H */\n");
    out
}

/// `tairix_hwtree.h` — the architecture-neutral hardware tree.
///
/// Declares the hardware-tree version, the root-parent sentinel, the array
/// bounds, the packed little-endian `*_WIRE_LEN` of each record, the
/// closed device-class / match-kind / resource-kind enumerations as
/// `TAIRIX_HW_*` macros, and the `#[repr(C)]` record layouts as typedefs.
/// Every numeric value is read from `lib/abi`; only the C spelling lives
/// here.
fn generate_hwtree() -> String {
    use std::fmt::Write as _;
    use tairix_abi::driver::net::MAC_ADDRESS_LEN;
    let mut out = banner("Architecture-neutral hardware tree (AGENTS.md sec.18.1).");
    out.push_str("#ifndef TAIRIX_HWTREE_H\n#define TAIRIX_HWTREE_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Hardware-tree ABI version. */\n");
    let _ = writeln!(out, "#define TAIRIX_HWTREE_VERSION {HWTREE_VERSION_V1}u");
    out.push_str("/* Parent id marking a node with no parent (a tree root). */\n");
    let _ = writeln!(out, "#define TAIRIX_HW_NODE_ROOT {HW_NODE_ROOT}u");
    out.push('\n');

    out.push_str("/* Array bounds. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_COMPATIBLE_MAX ((uintptr_t){HW_COMPATIBLE_MAX}u)"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_NODE_MAX_MATCH_KEYS ((uintptr_t){HW_NODE_MAX_MATCH_KEYS}u)"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_NODE_MAX_RESOURCES ((uintptr_t){HW_NODE_MAX_RESOURCES}u)"
    );
    out.push_str("/* Length, in bytes, of an Ethernet MAC address. */\n");
    let _ = writeln!(out, "#define TAIRIX_MAC_ADDRESS_LEN {MAC_ADDRESS_LEN}u");
    out.push('\n');

    out.push_str("/* Packed little-endian wire sizes, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_MATCH_KEY_WIRE_LEN {}u",
        HwMatchKey::WIRE_LEN
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_RESOURCE_WIRE_LEN {}u",
        HwResource::WIRE_LEN
    );
    out.push_str(
        "/* Resource flags, each meaningful within its own resource kind alone: a\n \
         * DMA flag and an IRQ flag may share a value. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_RES_FLAG_DMA_TRANSLATED {}u",
        HwResource::DMA_TRANSLATED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_RES_FLAG_DMA_SNOOPED {}u",
        HwResource::DMA_SNOOPED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_RES_FLAG_IRQ_MESSAGE {}u",
        tairix_abi::hwtree::IRQ_MESSAGE
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_RES_FLAG_IRQ_EDGE {}u",
        tairix_abi::hwtree::IRQ_EDGE
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_HW_NODE_HEADER_LEN {HW_NODE_HEADER_LEN}u"
    );
    let _ = writeln!(out, "#define TAIRIX_HW_NODE_WIRE_LEN {}u", HwNode::WIRE_LEN);
    out.push('\n');

    hwtree_enum_macros(&mut out);
    hwtree_structs(&mut out);

    out.push_str("#endif /* TAIRIX_HWTREE_H */\n");
    out
}

/// Emit the closed device-class / match-kind / resource-kind enumerations
/// as `TAIRIX_HW_*` macros, reading every value from `lib/abi`.
fn hwtree_enum_macros(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* Device classes (uint16_t). */\n");
    for (name, class) in [
        ("ROOT", HwDeviceClass::Root),
        ("BUS", HwDeviceClass::Bus),
        ("CPU", HwDeviceClass::Cpu),
        ("MEMORY", HwDeviceClass::Memory),
        ("TIMER", HwDeviceClass::Timer),
        ("INTERRUPT_CONTROLLER", HwDeviceClass::InterruptController),
        ("DISPLAY", HwDeviceClass::Display),
        ("INPUT", HwDeviceClass::Input),
        ("NETWORK", HwDeviceClass::Network),
        ("STORAGE", HwDeviceClass::Storage),
        ("SERIAL", HwDeviceClass::Serial),
        ("RTC", HwDeviceClass::Rtc),
        ("ACCELERATOR", HwDeviceClass::Accelerator),
        ("AUDIO", HwDeviceClass::Audio),
        ("DMA", HwDeviceClass::Dma),
        ("IOMMU", HwDeviceClass::Iommu),
        ("OTHER", HwDeviceClass::Other),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_HW_CLASS_{name} ((uint16_t){}u)",
            class.as_u16()
        );
    }
    out.push('\n');

    out.push_str("/* How a node's last driver ended (uint8_t), kernel-recorded. */\n");
    for ending in tairix_abi::driver::DriverEnding::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_HW_ENDING_{} ((uint8_t){}u)",
            ending.name().to_ascii_uppercase(),
            ending.as_u8()
        );
    }
    out.push('\n');

    out.push_str("/* Match-key kinds (uint16_t). */\n");
    for (name, kind) in [
        ("COMPATIBLE", HwMatchKind::Compatible),
        ("PCI", HwMatchKind::Pci),
        ("USB", HwMatchKind::Usb),
        ("VIRTIO", HwMatchKind::Virtio),
        ("SDIO", HwMatchKind::Sdio),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_HW_MATCH_{name} ((uint16_t){}u)",
            kind.as_u16()
        );
    }
    out.push('\n');

    out.push_str("/* Resource kinds (uint16_t). */\n");
    for kind in HwResourceKind::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_HW_RES_{} ((uint16_t){}u)",
            resource_kind_name(*kind),
            kind.as_u16()
        );
    }
    out.push('\n');

    out.push_str(
        "/* mmio_map caching (uint32_t): AS_GRANTED for every grant but a memory\n \
         * region, whose part takes the caching its device states. */\n",
    );
    for (name, caching) in [
        ("AS_GRANTED", None),
        ("WRITE_BACK", Some(RegionCaching::WriteBack)),
        ("WRITE_COMBINE", Some(RegionCaching::WriteCombine)),
        ("UNCACHED", Some(RegionCaching::Uncached)),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_REGION_CACHING_{name} ((uint32_t){}u)",
            RegionCaching::arg(caching)
        );
    }
    out.push('\n');

    out.push_str("/* Property keys (uint32_t). */\n");
    for key in HwProperty::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_HW_PROPERTY_{} ((uint32_t){}u)",
            property_name(*key),
            key.as_u32()
        );
    }
    out.push('\n');
}

/// The C spelling of one resource kind.
///
/// An exhaustive match over the ABI enum, so a kind added to `lib/abi`
/// cannot reach a C consumer's header as an unnamed discriminant — the
/// generator fails to compile until it is spelled.
fn resource_kind_name(kind: HwResourceKind) -> &'static str {
    match kind {
        HwResourceKind::Mmio => "MMIO",
        HwResourceKind::Irq => "IRQ",
        HwResourceKind::Port => "PORT",
        HwResourceKind::Dma => "DMA",
        HwResourceKind::BusWindow => "BUS_WINDOW",
        HwResourceKind::Endpoint => "ENDPOINT",
        HwResourceKind::Shared => "SHARED",
        HwResourceKind::Framebuffer => "FRAMEBUFFER",
        HwResourceKind::LinkAddress => "LINK_ADDRESS",
        HwResourceKind::LinkDuty => "LINK_DUTY",
        HwResourceKind::LinkRequest => "LINK_REQUEST",
        HwResourceKind::IommuStream => "IOMMU_STREAM",
        HwResourceKind::IommuReserved => "IOMMU_RESERVED",
        HwResourceKind::Property => "PROPERTY",
        HwResourceKind::IommuAlias => "IOMMU_ALIAS",
        HwResourceKind::IommuGroup => "IOMMU_GROUP",
        HwResourceKind::MsiDoorbell => "MSI_DOORBELL",
        HwResourceKind::Volume => "VOLUME",
        HwResourceKind::MemoryRegion => "MEMORY_REGION",
        HwResourceKind::Reset => "RESET",
        HwResourceKind::PowerDomain => "POWER_DOMAIN",
        HwResourceKind::DmaContext => "DMA_CONTEXT",
        HwResourceKind::IrqGate => "IRQ_GATE",
    }
}

/// The C spelling of one property key, exhaustive for the reason
/// [`resource_kind_name`] is.
fn property_name(key: HwProperty) -> &'static str {
    match key {
        HwProperty::UsbInterface => "USB_INTERFACE",
        HwProperty::FaultInterrupt => "FAULT_INTERRUPT",
        HwProperty::KernelDriven => "KERNEL_DRIVEN",
        HwProperty::UsbSpeed => "USB_SPEED",
        HwProperty::FixedClockRate => "FIXED_CLOCK_RATE",
        HwProperty::BusSpeed => "BUS_SPEED",
        HwProperty::RadioCoexistence => "RADIO_COEXISTENCE",
        HwProperty::ConsoleHost => "CONSOLE_HOST",
        HwProperty::BlockMedium => "BLOCK_MEDIUM",
        HwProperty::GpioHeaderLines => "GPIO_HEADER_LINES",
        HwProperty::ThermalCalibration => "THERMAL_CALIBRATION",
        HwProperty::ThermalZone => "THERMAL_ZONE",
        HwProperty::IoRail => "IO_RAIL",
        HwProperty::PowerRail => "POWER_RAIL",
        HwProperty::PhysicalAddressBits => "PHYSICAL_ADDRESS_BITS",
    }
}

/// Emit the `#[repr(C)]` hardware-tree record layouts as C typedefs.
fn hwtree_structs(out: &mut String) {
    out.push_str(
        "/* One match key on a node. Mirrors the #[repr(C)] layout; the packed\n\
         * little-endian wire size is TAIRIX_HW_MATCH_KEY_WIRE_LEN. */\n\
         typedef struct tairix_hw_match_key {\n\
         \x20   uint16_t kind;\n\
         \x20   uint8_t compatible_len;\n\
         \x20   uint16_t vendor;\n\
         \x20   uint16_t product;\n\
         \x20   uint32_t class_code;\n\
         \x20   uint8_t compatible[TAIRIX_HW_COMPATIBLE_MAX];\n\
         } tairix_hw_match_key_t;\n\n",
    );
    out.push_str(
        "/* One resource a node exposes, as a capability-grant request. */\n\
         typedef struct tairix_hw_resource {\n\
         \x20   uint16_t kind;\n\
         \x20   uint16_t capability;\n\
         \x20   uint32_t flags;\n\
         \x20   uint64_t base;\n\
         \x20   uint64_t length;\n\
         \x20   uint64_t translated_base;\n\
         } tairix_hw_resource_t;\n\n",
    );
    out.push_str(
        "/* One node in the hardware tree. Mirrors the #[repr(C)] layout; the\n\
         * packed little-endian wire size is TAIRIX_HW_NODE_WIRE_LEN. */\n\
         typedef struct tairix_hw_node {\n\
         \x20   uint32_t id;\n\
         \x20   uint32_t parent;\n\
         \x20   uint32_t address;\n\
         \x20   uint16_t device_class;\n\
         \x20   uint8_t match_key_count;\n\
         \x20   uint8_t resource_count;\n\
         \x20   uint8_t fault_health;\n\
         \x20   uint8_t served;\n\
         \x20   uint8_t presence;\n\
         \x20   uint8_t ending;\n\
         \x20   tairix_hw_match_key_t match_keys[TAIRIX_HW_NODE_MAX_MATCH_KEYS];\n\
         \x20   tairix_hw_resource_t resources[TAIRIX_HW_NODE_MAX_RESOURCES];\n\
         } tairix_hw_node_t;\n\n",
    );
}

/// `tairix_ipc.h` — the IPC message header and port-name wire types.
///
/// `tairix_ipc_message_header_t` mirrors the `#[repr(C)]` layout of
/// [`IpcMessageHeader`] and `tairix_port_name_t` that of [`PortName`]; each is
/// naturally aligned. Their packed little-endian *wire* size is the separate
/// `*_WIRE_LEN` macro. Every numeric value is read from `lib/abi`, never
/// re-typed; only the C spelling lives here.
fn generate_ipc() -> String {
    use std::fmt::Write as _;
    let mut out = banner("IPC message header and port-name wire types (AGENTS.md sec.4).");
    out.push_str("#ifndef TAIRIX_IPC_H\n#define TAIRIX_IPC_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Magic word identifying an abi-v1 IPC message (\"IPC1\" little-endian). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_IPC_MESSAGE_HEADER_MAGIC {IPC_MESSAGE_HEADER_MAGIC:#x}u"
    );
    out.push_str("/* Maximum payload length, in bytes, an IPC message header may advertise. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_IPC_MESSAGE_MAX_PAYLOAD_LEN {}u",
        tairix_abi::ipc::IPC_MESSAGE_MAX_PAYLOAD_LEN
    );
    out.push_str("/* Packed little-endian wire size of an IPC message header, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_IPC_MESSAGE_HEADER_WIRE_LEN {}u",
        IpcMessageHeader::WIRE_LEN
    );
    out.push('\n');

    out.push_str(
        "/* call_recv flags (uint32_t). Every undefined bit is reserved and must be zero. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CALL_RECV_FLAG_NON_BLOCKING {:#x}u",
        CallRecvFlags::NON_BLOCKING.bits()
    );
    out.push('\n');

    out.push_str("/* Maximum length, in bytes, of a port name (excludes the length byte). */\n");
    let _ = writeln!(out, "#define TAIRIX_PORT_NAME_MAX_LEN {PORT_NAME_MAX_LEN}u");
    out.push_str("/* Packed little-endian wire size of a port name, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_PORT_NAME_WIRE_LEN {}u",
        PortName::WIRE_LEN
    );
    out.push('\n');

    out.push_str(
        "/* IPC message header: prefixes every message; encoded little-endian on the wire. */\n\
         typedef struct tairix_ipc_message_header {\n\
         \x20   uint32_t magic;\n\
         \x20   uint16_t version;\n\
         \x20   uint16_t flags;\n\
         \x20   uint64_t endpoint;\n\
         \x20   uint64_t sender;\n\
         \x20   uint32_t payload_len;\n\
         \x20   uint32_t reserved;\n\
         } tairix_ipc_message_header_t;\n\n",
    );
    out.push_str(
        "/* Validated well-known IPC port name: NUL-padded name bytes + a length byte. */\n\
         typedef struct tairix_port_name {\n\
         \x20   uint8_t bytes[TAIRIX_PORT_NAME_MAX_LEN];\n\
         \x20   uint8_t len;\n\
         } tairix_port_name_t;\n\n",
    );

    out.push_str("#endif /* TAIRIX_IPC_H */\n");
    out
}

/// `tairix_stdinfo.h` — the Standard Information Stream ABI.
///
/// Declares the reserved `stdinfo` file descriptor, the framing version tags,
/// and the closed [`StdInfoKind`] / [`Severity`] discriminant sets. The kinds
/// and severities travel on the wire as strings; the `#[repr(u8)]`
/// discriminants are emitted so a C consumer can name each variant. Every
/// value is read from `lib/abi`, never re-typed; only the C spelling lives
/// here.
fn generate_stdinfo() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Standard Information Stream ABI (AGENTS.md sec.20).");
    out.push_str("#ifndef TAIRIX_STDINFO_H\n#define TAIRIX_STDINFO_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Reserved stdinfo file descriptor; no component may repurpose it. */\n");
    let _ = writeln!(out, "#define TAIRIX_STDINFO_FD {STDINFO_FD}u");
    out.push_str("/* stdinfo framing version tag for the frozen v1 framing. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_VERSION_V1 {STDINFO_VERSION_V1}u"
    );
    out.push_str("/* stdinfo framing version this header set describes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_VERSION_CURRENT {STDINFO_VERSION_CURRENT}u"
    );
    out.push('\n');

    out.push_str(
        "/* Closed set of record kinds (uint8_t). Wire spelling is the string in parens. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_KIND_OMISSION ((uint8_t){}u) /* \"{}\" */",
        StdInfoKind::Omission as u8,
        StdInfoKind::Omission.as_str()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_KIND_SUMMARY ((uint8_t){}u) /* \"{}\" */",
        StdInfoKind::Summary as u8,
        StdInfoKind::Summary.as_str()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_KIND_SCHEMA ((uint8_t){}u) /* \"{}\" */",
        StdInfoKind::Schema as u8,
        StdInfoKind::Schema.as_str()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_KIND_SUGGESTION ((uint8_t){}u) /* \"{}\" */",
        StdInfoKind::Suggestion as u8,
        StdInfoKind::Suggestion.as_str()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_KIND_CONTEXT ((uint8_t){}u) /* \"{}\" */",
        StdInfoKind::Context as u8,
        StdInfoKind::Context.as_str()
    );
    out.push('\n');

    out.push_str("/* Advisory severity (uint8_t). Security events use lib/log, not fd 3. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_SEVERITY_INFO ((uint8_t){}u) /* \"{}\" */",
        Severity::Info as u8,
        Severity::Info.as_str()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_STDINFO_SEVERITY_DEBUG ((uint8_t){}u) /* \"{}\" */",
        Severity::Debug as u8,
        Severity::Debug.as_str()
    );
    out.push('\n');

    out.push_str("#endif /* TAIRIX_STDINFO_H */\n");
    out
}

/// `tairix_manifest.h` — the signed `rxe` manifest header.
///
/// `tairix_manifest_header_t` mirrors the `#[repr(C)]` layout of
/// [`ManifestHeader`]: the fixed-size prefix of the signed manifest section of
/// an `rxe` binary. Its packed little-endian *wire* size is the separate
/// `TAIRIX_MANIFEST_HEADER_WIRE_LEN` macro (equal to the struct size here, as the
/// layout has no trailing padding). Every numeric value is read from
/// `lib/abi`, never re-typed; only the C spelling lives here.
fn generate_manifest() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Signed rxe manifest header (AGENTS.md sec.9).");
    out.push_str("#ifndef TAIRIX_MANIFEST_H\n#define TAIRIX_MANIFEST_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Magic word identifying an abi-v1 manifest (\"RXM1\" little-endian). */\n");
    let _ = writeln!(out, "#define TAIRIX_MANIFEST_MAGIC {MANIFEST_MAGIC:#x}u");
    out.push_str("/* Maximum number of capability identifiers a manifest may request. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_MANIFEST_MAX_CAPABILITIES {MANIFEST_MAX_CAPABILITIES}u"
    );
    out.push_str("/* Length, in bytes, of the linked syscall-table hash (SHA-256). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSCALL_TABLE_HASH_LEN {SYSCALL_TABLE_HASH_LEN}u"
    );
    out.push_str("/* Packed little-endian wire size of a manifest header, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_MANIFEST_HEADER_WIRE_LEN {}u",
        ManifestHeader::WIRE_LEN
    );
    out.push('\n');

    out.push_str(
        "/* Signed rxe manifest prefix; encoded little-endian on the wire. */\n\
         typedef struct tairix_manifest_header {\n\
         \x20   uint32_t magic;\n\
         \x20   uint32_t abi_version;\n\
         \x20   uint32_t flags;\n\
         \x20   uint16_t capability_count;\n\
         \x20   uint16_t reserved0;\n\
         \x20   uint8_t syscall_table_hash[TAIRIX_SYSCALL_TABLE_HASH_LEN];\n\
         \x20   uint8_t signer_pubkey[32];\n\
         \x20   uint8_t signature[64];\n\
         } tairix_manifest_header_t;\n\n",
    );

    out.push_str("#endif /* TAIRIX_MANIFEST_H */\n");
    out
}

/// `tairix_input.h` — the desktop input event ABI.
///
/// Declares the pointer ([`PointerInput`]), key edge ([`KeyEdge`]) and
/// keyboard ([`KeyInput`]) record magics and packed wire sizes, the untimed `pointer_inject` device time, the
/// `kind`, `button`, `key_class`, and modifier field codes, the
/// [`PointerButtonCode`] / [`NamedKeyCode`] `#[repr(u16)]` discriminant sets,
/// and the [`PhysicalKey`] usages `lib/abi` names. The records are
/// hand-serialised little-endian byte images (not a `#[repr(C)]` struct), so the header
/// exports their field codes and wire sizes rather than a C struct mirror; a
/// [`Errno`] decoder on the Rust side validates the bytes. Every value is read
/// from `lib/abi`, never re-typed; only the C spelling lives here.
fn generate_input() -> String {
    use std::fmt::Write as _;
    use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    let mut out = banner("Desktop pointer and keyboard input ABI (AGENTS.md sec.9, sec.10).");
    out.push_str("#ifndef TAIRIX_INPUT_H\n#define TAIRIX_INPUT_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    // Record magics ("PIN1" / "KED1" / "KIN1") and their packed little-endian
    // wire sizes.
    let _ = writeln!(
        out,
        "#define TAIRIX_POINTER_INPUT_MAGIC {POINTER_INPUT_MAGIC:#x}u"
    );
    let _ = writeln!(out, "#define TAIRIX_KEY_EDGE_MAGIC {KEY_EDGE_MAGIC:#x}u");
    let _ = writeln!(out, "#define TAIRIX_KEY_INPUT_MAGIC {KEY_INPUT_MAGIC:#x}u");
    let pwl = PointerInput::WIRE_LEN;
    let ewl = KeyEdge::WIRE_LEN;
    let kwl = KeyInput::WIRE_LEN;
    let _ = writeln!(out, "#define TAIRIX_POINTER_INPUT_WIRE_LEN {pwl}u");
    // What `pointer_read` writes: the record, then the `uint64_t` time it
    // happened at.
    let _ = writeln!(
        out,
        "#define TAIRIX_TIMED_POINTER_WIRE_LEN {}u",
        tairix_abi::TimedPointer::WIRE_LEN
    );
    let _ = writeln!(out, "#define TAIRIX_KEY_EDGE_WIRE_LEN {ewl}u");
    let _ = writeln!(out, "#define TAIRIX_KEY_INPUT_WIRE_LEN {kwl}u");
    // The unit a `Scrolled` record's displacements are counted in.
    let _ = writeln!(
        out,
        "#define TAIRIX_SCROLL_UNITS_PER_DETENT ((int32_t){SCROLL_UNITS_PER_DETENT})"
    );
    // The `pointer_inject` device time of a driver that cannot state one.
    let _ = writeln!(
        out,
        "#define TAIRIX_POINTER_EDGE_UNTIMED ((uint64_t){POINTER_EDGE_UNTIMED}u)"
    );
    out.push('\n');
    push_touch_frame(&mut out);

    // Each uint16_t field code, grouped by record field; `hex` selects the C
    // spelling (bitmask fields read better in hex). Only the names live here.
    let mut emit = |comment: &str, defs: &[(&str, u16)], hex: bool| {
        let _ = writeln!(out, "/* {comment} */");
        for &(name, value) in defs {
            if hex {
                let _ = writeln!(out, "#define {name} ((uint16_t){value:#x}u)");
            } else {
                let _ = writeln!(out, "#define {name} ((uint16_t){value}u)");
            }
        }
        out.push('\n');
    };
    emit(
        "Record `kind` codes: pointer moves/clicks/scroll, key down/up (uint16_t).",
        &INPUT_KINDS,
        false,
    );
    emit(
        "`button` (motion=none, else a button) and keyboard `key_class` (none=typed nothing) codes (uint16_t).",
        &[
            ("TAIRIX_INPUT_BUTTON_NONE", BUTTON_NONE),
            (
                "TAIRIX_POINTER_BUTTON_PRIMARY",
                PointerButtonCode::Primary.code(),
            ),
            (
                "TAIRIX_POINTER_BUTTON_SECONDARY",
                PointerButtonCode::Secondary.code(),
            ),
            (
                "TAIRIX_POINTER_BUTTON_MIDDLE",
                PointerButtonCode::Middle.code(),
            ),
            ("TAIRIX_KEY_CLASS_NONE", KEY_CLASS_NONE),
            ("TAIRIX_KEY_CLASS_CHAR", KEY_CLASS_CHAR),
            ("TAIRIX_KEY_CLASS_NAMED", KEY_CLASS_NAMED),
        ],
        false,
    );
    emit(
        "Modifier bits held while a key event was produced (uint16_t).",
        &[
            ("TAIRIX_MOD_SHIFT", MOD_SHIFT),
            ("TAIRIX_MOD_CTRL", MOD_CTRL),
            ("TAIRIX_MOD_ALT", MOD_ALT),
            ("TAIRIX_MOD_META", MOD_META),
            ("TAIRIX_MOD_MASK", MOD_MASK),
        ],
        true,
    );
    emit(
        "Named non-character key codes carried in a record's `named` field (uint16_t).",
        &NAMED_KEY_CODES,
        false,
    );
    emit(
        "Physical keys: a key edge's `usage` field (bytes 8..10) and a key record's `physical` field (bytes 18..20) are its HID Keyboard/Keypad-page usage; these are the ones the ABI names (uint16_t).",
        &PHYSICAL_KEYS,
        true,
    );

    out.push_str("#endif /* TAIRIX_INPUT_H */\n");
    out
}

/// The touch frame a C driver injects with `tairix_sys_touch_inject`: its
/// magic, size and contact bound, and the codes its byte fields carry.
fn push_touch_frame(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::touch::{
        TouchButtons, TouchFrame, TouchSurface, CONTACT_PALM, CONTACT_TOUCHING, TOUCH_CONTACTS_MAX,
        TOUCH_FRAME_MAGIC,
    };
    let _ = writeln!(
        out,
        "/* Touch frame (\"TCH1\"): magic, size, contact bound. */"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_TOUCH_FRAME_MAGIC {TOUCH_FRAME_MAGIC:#x}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_TOUCH_FRAME_WIRE_LEN {}u",
        TouchFrame::WIRE_LEN
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_TOUCH_CONTACTS_MAX {TOUCH_CONTACTS_MAX}u"
    );
    let _ = writeln!(
        out,
        "/* Touch `surface` codes, button bits and contact flags (uint8_t). */"
    );
    for (name, value) in [
        (
            "TAIRIX_TOUCH_SURFACE_TOUCHPAD",
            TouchSurface::Touchpad.code(),
        ),
        (
            "TAIRIX_TOUCH_SURFACE_CLICKPAD",
            TouchSurface::Clickpad.code(),
        ),
        ("TAIRIX_TOUCH_SURFACE_SCREEN", TouchSurface::Screen.code()),
        ("TAIRIX_TOUCH_BUTTON_PRIMARY", TouchButtons::PRIMARY),
        ("TAIRIX_TOUCH_BUTTON_SECONDARY", TouchButtons::SECONDARY),
        ("TAIRIX_TOUCH_BUTTON_MIDDLE", TouchButtons::MIDDLE),
        ("TAIRIX_TOUCH_CONTACT_TOUCHING", CONTACT_TOUCHING),
        ("TAIRIX_TOUCH_CONTACT_PALM", CONTACT_PALM),
    ] {
        let _ = writeln!(out, "#define {name} ((uint8_t){value}u)");
    }
    out.push('\n');
}

/// The C spelling of each [`NamedKeyCode`] variant paired with its frozen wire
/// code, read from `lib/abi` via [`NamedKeyCode::code`]. Only the C *name*
/// lives here (Rust offers no variant-name reflection); the numeric value is
/// the source of truth and is pinned by the in-module test.
/// The input records' `kind` codes, shared by the generator and its test.
const INPUT_KINDS: [(&str, u16); 6] = [
    ("TAIRIX_INPUT_KIND_MOVED_BY", KIND_MOVED_BY),
    ("TAIRIX_INPUT_KIND_PRESSED", KIND_PRESSED),
    ("TAIRIX_INPUT_KIND_RELEASED", KIND_RELEASED),
    ("TAIRIX_INPUT_KIND_SCROLLED", KIND_SCROLLED),
    ("TAIRIX_INPUT_KIND_KEY_PRESSED", KIND_KEY_PRESSED),
    ("TAIRIX_INPUT_KIND_KEY_RELEASED", KIND_KEY_RELEASED),
];

/// The [`PhysicalKey`] constants `lib/abi` names.
const PHYSICAL_KEYS: [(&str, u16); 16] = [
    ("TAIRIX_PHYSICAL_KEY_A", PhysicalKey::A.usage()),
    ("TAIRIX_PHYSICAL_KEY_DIGIT_3", PhysicalKey::DIGIT_3.usage()),
    ("TAIRIX_PHYSICAL_KEY_DIGIT_4", PhysicalKey::DIGIT_4.usage()),
    ("TAIRIX_PHYSICAL_KEY_DIGIT_5", PhysicalKey::DIGIT_5.usage()),
    ("TAIRIX_PHYSICAL_KEY_ESCAPE", PhysicalKey::ESCAPE.usage()),
    ("TAIRIX_PHYSICAL_KEY_SPACE", PhysicalKey::SPACE.usage()),
    (
        "TAIRIX_PHYSICAL_KEY_CAPS_LOCK",
        PhysicalKey::CAPS_LOCK.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_NUM_LOCK",
        PhysicalKey::NUM_LOCK.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_LEFT_CTRL",
        PhysicalKey::LEFT_CTRL.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_LEFT_SHIFT",
        PhysicalKey::LEFT_SHIFT.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_LEFT_ALT",
        PhysicalKey::LEFT_ALT.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_LEFT_GUI",
        PhysicalKey::LEFT_GUI.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_RIGHT_CTRL",
        PhysicalKey::RIGHT_CTRL.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_RIGHT_SHIFT",
        PhysicalKey::RIGHT_SHIFT.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_RIGHT_ALT",
        PhysicalKey::RIGHT_ALT.usage(),
    ),
    (
        "TAIRIX_PHYSICAL_KEY_RIGHT_GUI",
        PhysicalKey::RIGHT_GUI.usage(),
    ),
];

const NAMED_KEY_CODES: [(&str, u16); 26] = [
    ("TAIRIX_KEY_ENTER", NamedKeyCode::Enter.code()),
    ("TAIRIX_KEY_ESCAPE", NamedKeyCode::Escape.code()),
    ("TAIRIX_KEY_BACKSPACE", NamedKeyCode::Backspace.code()),
    ("TAIRIX_KEY_TAB", NamedKeyCode::Tab.code()),
    ("TAIRIX_KEY_DELETE", NamedKeyCode::Delete.code()),
    ("TAIRIX_KEY_INSERT", NamedKeyCode::Insert.code()),
    ("TAIRIX_KEY_HOME", NamedKeyCode::Home.code()),
    ("TAIRIX_KEY_END", NamedKeyCode::End.code()),
    ("TAIRIX_KEY_PAGE_UP", NamedKeyCode::PageUp.code()),
    ("TAIRIX_KEY_PAGE_DOWN", NamedKeyCode::PageDown.code()),
    ("TAIRIX_KEY_LEFT", NamedKeyCode::Left.code()),
    ("TAIRIX_KEY_RIGHT", NamedKeyCode::Right.code()),
    ("TAIRIX_KEY_UP", NamedKeyCode::Up.code()),
    ("TAIRIX_KEY_DOWN", NamedKeyCode::Down.code()),
    ("TAIRIX_KEY_F1", NamedKeyCode::F1.code()),
    ("TAIRIX_KEY_F2", NamedKeyCode::F2.code()),
    ("TAIRIX_KEY_F3", NamedKeyCode::F3.code()),
    ("TAIRIX_KEY_F4", NamedKeyCode::F4.code()),
    ("TAIRIX_KEY_F5", NamedKeyCode::F5.code()),
    ("TAIRIX_KEY_F6", NamedKeyCode::F6.code()),
    ("TAIRIX_KEY_F7", NamedKeyCode::F7.code()),
    ("TAIRIX_KEY_F8", NamedKeyCode::F8.code()),
    ("TAIRIX_KEY_F9", NamedKeyCode::F9.code()),
    ("TAIRIX_KEY_F10", NamedKeyCode::F10.code()),
    ("TAIRIX_KEY_F11", NamedKeyCode::F11.code()),
    ("TAIRIX_KEY_F12", NamedKeyCode::F12.code()),
];

/// `tairix_appinfo.h` — the application-bundle manifest ABI.
///
/// `tairix_appinfo_header_t` mirrors the `#[repr(C)]` layout of [`AppInfoHeader`]
/// (the signed manifest prefix; naturally aligned with no trailing padding, so
/// the struct size equals the wire size). Alongside it the header declares the
/// `APPINFO_*` / `BUNDLE_*` / `MIME_*` size and count limits, the curated
/// shared-library directory ([`SYSTEM_LIBRARIES_DIR`]), the fixed set of
/// permitted bundle top-level entry names ([`BundleEntry::as_str`]), and the
/// [`LibraryScope`] discriminants. Every numeric value, name, and discriminant
/// is read from `lib/abi`, never re-typed; only the C spelling lives here.
/// The `TAIRIX_PROGRAM_KIND_*` wire values, one per kind.
fn emit_program_kinds(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* A program's kind, signed in the manifest's `kind` byte: where it may run from. */\n",
    );
    for kind in tairix_abi::ProgramKind::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_PROGRAM_KIND_{} ((uint8_t){}u)",
            kind.as_str().to_ascii_uppercase(),
            kind.to_wire()
        );
    }
    out.push('\n');
}

/// Each bound the `AppInfo` manifest is held to, as the header names it: what
/// it bounds, its name after `TAIRIX_`, and its value.
const APPINFO_LIMITS: [(&str, &str, &dyn core::fmt::Display); 16] = [
    (
        "Maximum number of capability identifiers a manifest may request.",
        "APPINFO_MAX_CAPABILITIES",
        &APPINFO_MAX_CAPABILITIES,
    ),
    (
        "Maximum number of MIME / file-type associations a bundle may declare.",
        "APPINFO_MAX_MIME",
        &APPINFO_MAX_MIME,
    ),
    (
        "Maximum length, in bytes, of a bundle identifier.",
        "BUNDLE_ID_MAX",
        &BUNDLE_ID_MAX,
    ),
    (
        "Maximum length, in bytes, of a bundle's program name (its command word).",
        "BUNDLE_NAME_MAX",
        &BUNDLE_NAME_MAX,
    ),
    (
        "Maximum length, in bytes, of a bundle's human-readable title.",
        "BUNDLE_TITLE_MAX",
        &BUNDLE_TITLE_MAX,
    ),
    (
        "Maximum length, in bytes, of a bundle version string.",
        "BUNDLE_VERSION_MAX",
        &BUNDLE_VERSION_MAX,
    ),
    (
        "Maximum length, in bytes, of one declared MIME-type string.",
        "MIME_TYPE_MAX",
        &MIME_TYPE_MAX,
    ),
    (
        "Encoded length of one MIME-type body entry (length byte + buffer).",
        "MIME_ENTRY_LEN",
        &MIME_ENTRY_LEN,
    ),
    (
        "Maximum number of service types a bundle may declare it browses for.",
        "APPINFO_MAX_BROWSE",
        &APPINFO_MAX_BROWSE,
    ),
    (
        "Maximum number of service types a bundle may declare it publishes.",
        "APPINFO_MAX_PUBLISH",
        &APPINFO_MAX_PUBLISH,
    ),
    (
        "Encoded length of one browsed or published service type (transport, length, name buffer).",
        "SERVICE_TYPE_ENTRY_LEN",
        &SERVICE_TYPE_ENTRY_LEN,
    ),
    (
        "Maximum length, in bytes, of a bundle's library icon asset name.",
        "LIBRARY_ICON_MAX",
        &LIBRARY_ICON_MAX,
    ),
    (
        "Maximum length, in bytes, of a bundle's one-line purpose.",
        "BUNDLE_PURPOSE_MAX",
        &BUNDLE_PURPOSE_MAX,
    ),
    (
        "Maximum length, in bytes, of a bundle's author attribution.",
        "BUNDLE_AUTHOR_MAX",
        &BUNDLE_AUTHOR_MAX,
    ),
    (
        "Maximum length, in bytes, of an application's documents folder name.",
        "DOCUMENTS_FOLDER_MAX",
        &DOCUMENTS_FOLDER_MAX,
    ),
    (
        "Packed little-endian wire size of an AppInfo header, in bytes.",
        "APPINFO_HEADER_WIRE_LEN",
        &AppInfoHeader::WIRE_LEN,
    ),
];

fn generate_appinfo() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Application-bundle manifest ABI (AGENTS.md sec.16.5, sec.16.4).");
    out.push_str("#ifndef TAIRIX_APPINFO_H\n#define TAIRIX_APPINFO_H\n\n");
    // The syscall-table hash length is defined once, beside the driver
    // manifest that first needed it, and reused here rather than restated.
    out.push_str("#include <stdint.h>\n#include \"tairix_manifest.h\"\n\n");

    out.push_str(
        "/* Magic word identifying an abi-v1 AppInfo manifest (\"RAI1\" little-endian). */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_APPINFO_MAGIC {APPINFO_MAGIC:#x}u");
    for (what, name, value) in APPINFO_LIMITS {
        let _ = writeln!(out, "/* {what} */\n#define TAIRIX_{name} {value}u");
    }
    out.push('\n');

    out.push_str("/* Curated, OS-provided shared-library directory (AGENTS.md sec.16.4). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSTEM_LIBRARIES_DIR \"{SYSTEM_LIBRARIES_DIR}\""
    );
    out.push('\n');

    out.push_str(
        "/* Fixed set of names permitted at a bundle's top level (AGENTS.md sec.16.5). */\n",
    );
    for entry in BundleEntry::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_BUNDLE_ENTRY_{} \"{}\"",
            entry.as_str().to_ascii_uppercase(),
            entry.as_str()
        );
    }
    out.push('\n');

    out.push_str(
        "/* Which permitted root a shared-library reference resolved against (uint8_t). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LIBRARY_SCOPE_BUNDLE ((uint8_t){}u)",
        LibraryScope::Bundle as u8
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LIBRARY_SCOPE_SYSTEM ((uint8_t){}u)",
        LibraryScope::System as u8
    );
    out.push('\n');

    emit_library_listing_bytes(&mut out);
    emit_program_kinds(&mut out);

    out.push_str("/* Signed AppInfo manifest prefix; encoded little-endian on the wire. */\n");
    out.push_str("typedef struct tairix_appinfo_header {\n");
    for &(declaration, _) in APPINFO_HEADER_FIELDS {
        let _ = writeln!(out, "    {declaration};");
    }
    out.push_str("} tairix_appinfo_header_t;\n");

    out.push_str("#endif /* TAIRIX_APPINFO_H */\n");
    out
}

/// The C mirror of [`AppInfoHeader`], field by field in **wire order**: the
/// C declaration and the number of bytes it occupies.
///
/// `AppInfoHeader`'s declaration order is its wire order (`lib/abi` pins that
/// field by field), so emitting the mirror from one ordered table and
/// checking the widths sum to [`AppInfoHeader::WIRE_LEN`] is what stops the C
/// view drifting into a differently-shaped struct of the same name — which a
/// third-party program would fill in to write a manifest the loader cannot
/// read.
/// Array extents are spelled with the same macros the header defines from
/// `lib/abi`, so an extent and its byte count cannot disagree either.
const APPINFO_HEADER_FIELDS: &[(&str, usize)] = &[
    ("uint32_t magic", 4),
    ("uint32_t abi_version", 4),
    ("uint32_t flags", 4),
    ("uint16_t capability_count", 2),
    ("uint16_t mime_count", 2),
    ("uint16_t browse_count", 2),
    ("uint8_t kind", 1),
    ("uint8_t option_count", 1),
    ("uint8_t id_len", 1),
    ("uint8_t name_len", 1),
    ("uint8_t version_len", 1),
    ("uint8_t library_icon_len", 1),
    ("uint8_t library", 1),
    ("uint8_t purpose_len", 1),
    ("uint8_t author_len", 1),
    ("uint8_t title_len", 1),
    ("uint8_t documents_folder_len", 1),
    ("uint8_t publish_count", 1),
    ("uint8_t padding[2]", 2),
    ("uint8_t id[TAIRIX_BUNDLE_ID_MAX]", BUNDLE_ID_MAX),
    ("uint8_t name[TAIRIX_BUNDLE_NAME_MAX]", BUNDLE_NAME_MAX),
    (
        "uint8_t version[TAIRIX_BUNDLE_VERSION_MAX]",
        BUNDLE_VERSION_MAX,
    ),
    (
        "uint8_t library_icon[TAIRIX_LIBRARY_ICON_MAX]",
        LIBRARY_ICON_MAX,
    ),
    (
        "uint8_t purpose[TAIRIX_BUNDLE_PURPOSE_MAX]",
        BUNDLE_PURPOSE_MAX,
    ),
    (
        "uint8_t author[TAIRIX_BUNDLE_AUTHOR_MAX]",
        BUNDLE_AUTHOR_MAX,
    ),
    ("uint8_t title[TAIRIX_BUNDLE_TITLE_MAX]", BUNDLE_TITLE_MAX),
    (
        "uint8_t documents_folder[TAIRIX_DOCUMENTS_FOLDER_MAX]",
        DOCUMENTS_FOLDER_MAX,
    ),
    (
        "uint8_t syscall_table_hash[TAIRIX_SYSCALL_TABLE_HASH_LEN]",
        SYSCALL_TABLE_HASH_LEN,
    ),
    ("uint8_t content_hash[32]", 32),
    ("uint8_t signer_pubkey[32]", 32),
    ("uint8_t publisher_pubkey[32]", 32),
    ("uint8_t publisher_cert[64]", 64),
    ("uint8_t signature[64]", 64),
];

/// Emit the program-library listing wire bytes (the `AppInfoHeader::library`
/// field's vocabulary): `TAIRIX_APPINFO_LIBRARY_NONE` for a bundle the
/// desktop's launcher never lists, plus one constant per closed
/// [`LibraryCategory`] folder — every value read from `lib/abi`'s own wire
/// encoding, never re-typed.
fn emit_library_listing_bytes(out: &mut String) {
    use std::fmt::Write as _;

    out.push_str(
        "/* Program-library listing wire byte (`library` field): not listed, or the\n\
         \x20* folder the bundle files itself under (uint8_t). */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_APPINFO_LIBRARY_NONE ((uint8_t)0u)");
    for category in LibraryCategory::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_APPINFO_LIBRARY_{} ((uint8_t){}u)",
            category.as_str().to_ascii_uppercase(),
            LibraryCategory::to_wire(Some(category))
        );
    }
    out.push('\n');
}

/// `tairix_rxe.h` — the `rxe` load-image table and load-time hardening
/// policy.
///
/// `tairix_load_header_t` mirrors the `#[repr(C)]` layout of [`LoadHeader`] (the
/// fixed image prefix; naturally aligned, so the struct size equals the wire
/// size). A [`Segment`] record is hand-serialised, so the header exports its
/// packed wire size (`TAIRIX_SEGMENT_WIRE_LEN`) and the `TAIRIX_SEG_FLAG_*` field
/// codes rather than a C struct mirror. Alongside them the header declares the
/// `TAIRIX_LOAD_MAGIC` / `TAIRIX_RXE_PAGE_SIZE` / `TAIRIX_LOAD_MAX_SEGMENTS` /
/// `TAIRIX_LOAD_FLAG_PIE` constants and the [`RxePermission`] discriminants.
/// Every numeric value and discriminant is read from `lib/abi`, never
/// re-typed; only the C spelling lives here.
fn generate_rxe() -> String {
    use std::fmt::Write as _;
    let mut out =
        banner("rxe load-image table and load-time hardening (AGENTS.md sec.9, sec.19.2).");
    out.push_str("#ifndef TAIRIX_RXE_H\n#define TAIRIX_RXE_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str("/* Magic word identifying an abi-v1 load header (\"RXEL\" little-endian). */\n");
    let _ = writeln!(out, "#define TAIRIX_LOAD_MAGIC {LOAD_MAGIC:#x}u");
    out.push_str("/* Page size the load image is expressed in, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_RXE_PAGE_SIZE ((uint64_t){RXE_PAGE_SIZE}ull)"
    );
    out.push_str("/* Maximum number of segment records a single load image may carry. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_MAX_SEGMENTS ((uintptr_t){LOAD_MAX_SEGMENTS}u)"
    );
    out.push_str("/* Maximum number of needed-library references a load image may declare. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_MAX_NEEDED ((uintptr_t){LOAD_MAX_NEEDED}u)"
    );
    out.push_str("/* Maximum length, in bytes, of a needed-library reference path. */\n");
    let _ = writeln!(out, "#define TAIRIX_LIBREF_MAX ((uintptr_t){LIBREF_MAX}u)");
    out.push('\n');

    out.push_str("/* Load-header flag bits (uint32_t). Every undefined bit must be zero. */\n");
    out.push_str("/* The image is position-independent (PIE); required by sec.19.2. */\n");
    let _ = writeln!(out, "#define TAIRIX_LOAD_FLAG_PIE {LOAD_FLAG_PIE:#x}u");
    out.push('\n');

    out.push_str("/* Segment flag bits (uint32_t) in a packed segment record. */\n");
    let _ = writeln!(out, "#define TAIRIX_SEG_FLAG_READ {SEG_FLAG_READ:#x}u");
    let _ = writeln!(out, "#define TAIRIX_SEG_FLAG_WRITE {SEG_FLAG_WRITE:#x}u");
    let _ = writeln!(out, "#define TAIRIX_SEG_FLAG_EXEC {SEG_FLAG_EXEC:#x}u");
    out.push('\n');

    out.push_str("/* Packed little-endian wire size of a load header, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_HEADER_WIRE_LEN {}u",
        LoadHeader::WIRE_LEN
    );
    out.push_str("/* Packed little-endian wire size of one segment record, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SEGMENT_WIRE_LEN {}u",
        Segment::WIRE_LEN
    );
    out.push_str("/* Packed little-endian wire size of one needed-library record, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_NEEDED_LIBRARY_WIRE_LEN {}u",
        NeededLibrary::WIRE_LEN
    );
    out.push('\n');

    out.push_str("/* W^X-clean permission a segment is mapped with (uint8_t). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_RXE_PERMISSION_READ_ONLY ((uint8_t){}u)",
        RxePermission::ReadOnly as u8
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_RXE_PERMISSION_READ_EXECUTE ((uint8_t){}u)",
        RxePermission::ReadExecute as u8
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_RXE_PERMISSION_READ_WRITE ((uint8_t){}u)",
        RxePermission::ReadWrite as u8
    );
    out.push('\n');

    out.push_str(
        "/* Fixed rxe load-image prefix; encoded little-endian on the wire. */\n\
         typedef struct tairix_load_header {\n\
         \x20   uint32_t magic;\n\
         \x20   uint32_t abi_version;\n\
         \x20   uint32_t flags;\n\
         \x20   uint16_t segment_count;\n\
         \x20   uint16_t needed_count;\n\
         \x20   uint64_t entry;\n",
    );
    let _ = writeln!(out, "\x20   uint8_t cfi_tag[{SYSCALL_TABLE_HASH_LEN}];");
    out.push_str("} tairix_load_header_t;\n\n");

    out.push_str("#endif /* TAIRIX_RXE_H */\n");
    out
}

/// `tairix_process.h` — the process startup vector the kernel hands a freshly
/// spawned program (`plans/CCOMPAT.md` CC3).
///
/// `tairix_process_start_header_t` mirrors the `#[repr(C)]` layout of
/// [`ProcessStartHeader`] (the fixed block prefix; naturally aligned, so the
/// struct size equals the wire size) and `tairix_string_slot_t` that of
/// [`StringSlot`] (one `(offset, len)` reference into the block's string
/// region). Alongside them the header declares the `TAIRIX_PROCESS_START_MAGIC`
/// magic, the `TAIRIX_PROCESS_START_MAX_*` limits, and the packed `*_WIRE_LEN`
/// sizes. Every numeric value is read from `lib/abi`, never re-typed; only the
/// C spelling lives here.
fn generate_process() -> String {
    use std::fmt::Write as _;
    let mut out = banner(
        "Process startup vector handed to a freshly spawned program \
         (AGENTS.md sec.16.5; plans/CCOMPAT.md CC3).",
    );
    out.push_str("#ifndef TAIRIX_PROCESS_H\n#define TAIRIX_PROCESS_H\n\n");
    out.push_str("#include <stdint.h>\n\n");

    out.push_str(
        "/* Magic word identifying an abi-v1 startup-vector block (\"PSV1\" little-endian). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_START_MAGIC {PROCESS_START_MAGIC:#x}u"
    );
    out.push_str(
        "/* Maximum number of strings (arguments + environment entries) a vector may carry. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_START_MAX_STRINGS {PROCESS_START_MAX_STRINGS}u"
    );
    out.push_str("/* Maximum length, in bytes, of one argument or environment string. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_START_MAX_STRING_LEN {PROCESS_START_MAX_STRING_LEN}u"
    );
    out.push_str("/* Maximum total size, in bytes, of a startup-vector block. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_START_MAX_TOTAL_LEN ((uint64_t){PROCESS_START_MAX_TOTAL_LEN}ull)"
    );
    out.push('\n');

    out.push_str(
        "/* `console` argument to tairix_sys_spawn: attach the child to the caller's own\n\
         \x20* console (any other value names an installed console index, see\n\
         \x20* tairix_sys_console_count). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CONSOLE_INHERIT ((uint64_t){CONSOLE_INHERIT:#x}ull)"
    );
    out.push_str(
        "/* `target_uid` argument to tairix_sys_spawn: start the child under the\n\
         \x20* caller's own credential (any other value switches to that user, which\n\
         \x20* requires TAIRIX_CAP_SPAWN_AS_USER). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SPAWN_UID_INHERIT ((uint32_t){SPAWN_UID_INHERIT:#x}u)"
    );
    out.push_str(
        "/* `stack_len` argument to tairix_sys_thread_create: give the new thread the\n\
         \x20* kernel's default per-thread stack (the caller's effective stack-bytes\n\
         \x20* bound) instead of naming a size. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_THREAD_STACK_DEFAULT ((uintptr_t){THREAD_STACK_DEFAULT}u)"
    );
    out.push('\n');

    out.push_str("/* Packed little-endian wire size of a startup-vector header, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_START_HEADER_WIRE_LEN {}u",
        ProcessStartHeader::WIRE_LEN
    );
    out.push_str("/* Packed little-endian wire size of one string slot, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_STRING_SLOT_WIRE_LEN {}u",
        StringSlot::WIRE_LEN
    );
    out.push('\n');

    out.push_str(
        "/* One string's (offset, len) reference into the block; encoded little-endian. */\n\
         typedef struct tairix_string_slot {\n\
         \x20   uint32_t offset;\n\
         \x20   uint32_t len;\n\
         } tairix_string_slot_t;\n\n",
    );
    out.push_str(
        "/* Fixed startup-vector block prefix; followed by the slot table then string data. */\n\
         typedef struct tairix_process_start_header {\n\
         \x20   uint32_t magic;\n\
         \x20   uint32_t abi_version;\n\
         \x20   uint32_t arg_count;\n\
         \x20   uint32_t env_count;\n\
         \x20   uint64_t total_len;\n\
         \x20   uint64_t canary;\n\
         \x20   uint64_t cpu_features;\n\
         \x20   uint64_t heap_base;\n\
         \x20   uint64_t heap_len;\n\
         } tairix_process_start_header_t;\n\n",
    );

    out.push_str("#endif /* TAIRIX_PROCESS_H */\n");
    out
}

/// `tairix_sysinfo.h` — the System Information API surface.
///
/// Declares the `sysinfo-v1` framing (`TAIRIX_SYSINFO_VERSION_*` /
/// `TAIRIX_SYSINFO_REQUEST_MAGIC` / `TAIRIX_SYSINFO_MAX_PAYLOAD_LEN`), the
/// [`SysinfoQueryId`] well-known identifiers and their `TAIRIX_SYSINFO_QUERY_ID_MAX`
/// ceiling, the canonical registry-encoding constants
/// (`TAIRIX_SYSINFO_QUERY_NAME_MAX` / `_RECORD_LEN` / `_ENCODED_QUERY_TABLE_LEN`),
/// the [`ProcessState`] `#[repr(u8)]` discriminants, the inline-buffer size
/// limits (`TAIRIX_PROCESS_NAME_MAX`, `TAIRIX_MACHINE_ID_LEN`, `TAIRIX_HOSTNAME_MAX`,
/// `TAIRIX_MOUNT_*_MAX`), and a `#[repr(C)]` C struct mirror plus a packed
/// `*_WIRE_LEN` macro for each wire type: the [`SysinfoRequestHeader`]
/// envelope, the one [`PageRequest`] every list query's payload begins with,
/// and the records the queries answer. [`Uptime`]'s members are the
/// `tairix_duration64_t` / `tairix_time64_t` types from `tairix_time.h`; a
/// [`ResourceLimitRecord`]'s `limit` is the `tairix_resource_limit_t` from
/// `tairix_rlimit.h`. Every numeric value and
/// discriminant is read from `lib/abi`, never re-typed; only the C spelling
/// lives here.
fn generate_sysinfo() -> String {
    let mut out = banner("System Information API surface (AGENTS.md sec.16.6).");
    out.push_str("#ifndef TAIRIX_SYSINFO_H\n#define TAIRIX_SYSINFO_H\n\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include \"tairix_time.h\"\n");
    out.push_str("#include \"tairix_rlimit.h\"\n");
    out.push_str("#include \"tairix_driver.h\"\n\n");

    sysinfo_emit_framing(&mut out);
    sysinfo_emit_record_sizes(&mut out);
    out.push_str(SYSINFO_RECORD_TYPEDEFS);
    out.push_str("#endif /* TAIRIX_SYSINFO_H */\n");
    out
}

/// Emit the sysinfo framing, registry-encoding, query-id, and process-state
/// constants (every value read from `lib/abi`).
fn sysinfo_emit_framing(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* sysinfo protocol version tag for the frozen v1 surface. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_VERSION_V1 {SYSINFO_VERSION_V1}u"
    );
    out.push_str("/* sysinfo protocol version this header set describes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_VERSION_CURRENT {SYSINFO_VERSION_CURRENT}u"
    );
    out.push_str("/* Magic word identifying a sysinfo-v1 request (\"SYI1\" little-endian). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_REQUEST_MAGIC {SYSINFO_REQUEST_MAGIC:#x}u"
    );
    out.push_str(
        "/* Maximum request/response payload length, in bytes, a header may advertise. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_MAX_PAYLOAD_LEN {SYSINFO_MAX_PAYLOAD_LEN}u"
    );
    out.push_str(
        "/* A reply is a status word and at most REPLY_PAYLOAD_MAX bytes of records, so\n\
         * a list page holds REPLY_PAYLOAD_MAX / <record>_WIRE_LEN records. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_MAX_REPLY {}u",
        tairix_abi::sysinfo::SYSINFO_MAX_REPLY
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_REPLY_STATUS_LEN {SYSINFO_REPLY_STATUS_LEN}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_REPLY_PAYLOAD_MAX {SYSINFO_REPLY_PAYLOAD_MAX}u"
    );
    out.push_str("/* Inclusive upper bound on the sysinfo-v1 query identifier space. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_QUERY_ID_MAX {}u",
        SysinfoQueryId::MAX
    );
    out.push('\n');

    out.push_str(
        "/* Canonical query-registry encoding constants (the hashable registry image). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_QUERY_NAME_MAX {SYSINFO_QUERY_NAME_MAX}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_QUERY_RECORD_LEN {SYSINFO_QUERY_RECORD_LEN}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_ENCODED_QUERY_TABLE_LEN {ENCODED_QUERY_TABLE_LEN}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_LOAD_FIXED_SHIFT {}u",
        tairix_abi::LOAD_FIXED_SHIFT
    );
    out.push('\n');

    sysinfo_emit_query_ids(out);

    out.push_str("/* Process lifecycle state carried in a process record (uint8_t). */\n");
    let process_states = [
        ("TAIRIX_PROCESS_STATE_RUNNABLE", ProcessState::Runnable),
        ("TAIRIX_PROCESS_STATE_RUNNING", ProcessState::Running),
        ("TAIRIX_PROCESS_STATE_BLOCKED", ProcessState::Blocked),
        ("TAIRIX_PROCESS_STATE_ZOMBIE", ProcessState::Zombie),
        ("TAIRIX_PROCESS_STATE_STOPPED", ProcessState::Stopped),
    ];
    for (name, state) in process_states {
        let _ = writeln!(out, "#define {name} ((uint8_t){}u)", state.as_u8());
    }
    out.push_str(
        "/* tairix_process_record.cpu sentinel: the process is not currently scheduled. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_CPU_NONE ((uint8_t){PROCESS_CPU_NONE}u)"
    );
    out.push_str(
        "/* tairix_process_record.flags bits; every other bit is reserved and zero.\n\
         * SANDBOXED marks a capability-empty parser sandbox worker, owned by the\n\
         * process its parent_proc_id names. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_PROCESS_FLAG_SANDBOXED ((uint8_t){PROCESS_FLAG_SANDBOXED}u)"
    );
    out.push('\n');
}

/// Emit the well-known `sysinfo-v1` query identifiers (every value read
/// from `lib/abi`'s [`SysinfoQueryId`] constants).
fn sysinfo_emit_query_ids(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* Well-known sysinfo-v1 query identifiers (uint16_t). Do not renumber. */\n");
    // One macro per registry row, named from the row's own stable name,
    // so a query added to `lib/abi` appears here with no edit and the
    // header cannot fall behind the registry it is generated from.
    for spec in SYSINFO_QUERIES {
        let _ = writeln!(
            out,
            "#define TAIRIX_SYSINFO_QUERY_{} ((uint16_t){}u)",
            spec.name.to_ascii_uppercase(),
            spec.id.as_u16()
        );
    }
    out.push('\n');
}

/// Emit who owns a mount record's volume and what kind of volume it is, read
/// from `lib/abi` and spelled by an exhaustive match, so a class added there
/// fails this build until it is named here.
fn sysinfo_emit_mount_owners(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::sysinfo::{VolumeClass, MOUNT_NO_OWNER};
    out.push_str("/* A mount record's owner, or a view binding's binder, when there is none. */\n");
    let _ = writeln!(out, "#define TAIRIX_MOUNT_NO_OWNER {MOUNT_NO_OWNER:#x}u");
    out.push_str("/* The kind of volume a mount record describes (uint8_t). */\n");
    emit_u8_discriminants(out, "TAIRIX_VOLUME_CLASS", |raw| {
        VolumeClass::from_u8(raw).ok().map(|class| match class {
            VolumeClass::Local => "LOCAL",
            VolumeClass::Network => "NETWORK",
            VolumeClass::Image => "IMAGE",
            VolumeClass::Removable => "REMOVABLE",
        })
    });
}

/// Emit what a volume removal record carries: what became of the removed
/// volume's writes, and how many removals the kernel keeps.
fn sysinfo_emit_removals(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::sysinfo::{RemovedWrites, VOLUME_REMOVALS_KEPT};
    out.push_str("/* What became of a removed volume's unwritten writes (uint8_t). */\n");
    emit_u8_discriminants(out, "TAIRIX_REMOVED_WRITES", |raw| {
        RemovedWrites::from_u8(raw).ok().map(|writes| match writes {
            RemovedWrites::None => "NONE",
            RemovedWrites::Held => "HELD",
            RemovedWrites::Lost => "LOST",
        })
    });
    out.push_str("/* The most recent volume removals the kernel keeps. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_VOLUME_REMOVALS_KEPT {VOLUME_REMOVALS_KEPT}u"
    );
}

/// Emit the bytes of a storage-medium record (`tairix_blk_medium_t`), every
/// value read from the `lib/abi` definitions rather than re-typed, so the C
/// view cannot drift from the Rust encoder it publishes.
fn sysinfo_emit_mount_media(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::blkio::{
        BlkForm, BlkRemovabilityEvidence, BlkRotationEvidence, BlkTransport, BLK_EVIDENCE_NONE,
        BLK_FACT_UNKNOWN, BLK_REMOVABILITY_FIXED, BLK_REMOVABILITY_REMOVABLE,
        BLK_ROTATION_NON_ROTATING, BLK_ROTATION_ROTATING, BLK_TRANSPORT_UNDECLARED,
    };
    out.push_str(
        "/* The bytes of a tairix_blk_medium_t. A fact nothing established is\n\
         \x20  TAIRIX_BLK_FACT_UNKNOWN with TAIRIX_BLK_EVIDENCE_NONE; a device that\n\
         \x20  declared nothing has TAIRIX_BLK_TRANSPORT_UNDECLARED. */\n",
    );
    emit_u8_discriminants(out, "TAIRIX_BLK_TRANSPORT", |raw| {
        BlkTransport::from_u8(raw).map(|transport| match transport {
            BlkTransport::Ata => "ATA",
            BlkTransport::Nvme => "NVME",
            BlkTransport::Usb => "USB",
            BlkTransport::Sd => "SD",
            BlkTransport::Virtual => "VIRTUAL",
        })
    });
    let facts = [
        ("TAIRIX_BLK_TRANSPORT_UNDECLARED", BLK_TRANSPORT_UNDECLARED),
        ("TAIRIX_BLK_FACT_UNKNOWN", BLK_FACT_UNKNOWN),
        (
            "TAIRIX_BLK_ROTATION_NON_ROTATING",
            BLK_ROTATION_NON_ROTATING,
        ),
        ("TAIRIX_BLK_ROTATION_ROTATING", BLK_ROTATION_ROTATING),
        ("TAIRIX_BLK_REMOVABILITY_FIXED", BLK_REMOVABILITY_FIXED),
        (
            "TAIRIX_BLK_REMOVABILITY_REMOVABLE",
            BLK_REMOVABILITY_REMOVABLE,
        ),
        ("TAIRIX_BLK_EVIDENCE_NONE", BLK_EVIDENCE_NONE),
    ];
    for (name, value) in facts {
        let _ = writeln!(out, "#define {name} ((uint8_t){value}u)");
    }
    emit_u8_discriminants(out, "TAIRIX_BLK_ROTATION_EVIDENCE", |raw| {
        BlkRotationEvidence::from_u8(raw).map(|evidence| match evidence {
            BlkRotationEvidence::Transport => "TRANSPORT",
            BlkRotationEvidence::RotationRateVpd => "ROTATION_RATE_VPD",
            BlkRotationEvidence::AtaIdentify => "ATA_IDENTIFY",
        })
    });
    emit_u8_discriminants(out, "TAIRIX_BLK_REMOVABILITY_EVIDENCE", |raw| {
        BlkRemovabilityEvidence::from_u8(raw).map(|evidence| match evidence {
            BlkRemovabilityEvidence::Transport => "TRANSPORT",
            BlkRemovabilityEvidence::Inquiry => "INQUIRY",
            BlkRemovabilityEvidence::MediumAbsent => "MEDIUM_ABSENT",
        })
    });
    emit_u8_discriminants(out, "TAIRIX_BLK_FORM", |raw| {
        BlkForm::from_u8(raw).map(|form| match form {
            BlkForm::Unspecified => "UNSPECIFIED",
            BlkForm::OpticalDisc => "OPTICAL_DISC",
            BlkForm::FloppyDisk => "FLOPPY_DISK",
        })
    });
}

/// Emit the discriminants the DMA translation records carry: every value each
/// `#[repr(u8)]` enum in `lib/abi` decodes, spelled by an exhaustive match, so
/// a variant added there fails this build until it is named here.
fn sysinfo_emit_dma_states(out: &mut String) {
    use tairix_abi::sysinfo::{
        DmaFaultSignal, DmaOwnerState, DmaTables, DmaUnitFamily, DmaUnitState,
    };
    out.push_str("/* What a DMA translation record says of a unit and its owners (uint8_t). */\n");
    emit_u8_discriminants(out, "TAIRIX_DMA_UNIT_FAMILY", |raw| {
        DmaUnitFamily::from_u8(raw).ok().map(|family| match family {
            DmaUnitFamily::Unmatched => "UNMATCHED",
            DmaUnitFamily::Vtd => "VTD",
            DmaUnitFamily::AmdVi => "AMDVI",
            DmaUnitFamily::Smmuv3 => "SMMUV3",
            DmaUnitFamily::Riscv => "RISCV",
            DmaUnitFamily::VirtioPci => "VIRTIO_PCI",
            DmaUnitFamily::VirtioMmio => "VIRTIO_MMIO",
            DmaUnitFamily::V3d => "V3D",
        })
    });
    emit_u8_discriminants(out, "TAIRIX_DMA_UNIT_STATE", |raw| {
        DmaUnitState::from_u8(raw).ok().map(|state| match state {
            DmaUnitState::Translating => "TRANSLATING",
            DmaUnitState::Unmatched => "UNMATCHED",
            DmaUnitState::NoRegisters => "NO_REGISTERS",
            DmaUnitState::Failed => "FAILED",
            DmaUnitState::Withheld => "WITHHELD",
            DmaUnitState::Unconfined => "UNCONFINED",
            DmaUnitState::Unsnooped => "UNSNOOPED",
            DmaUnitState::Unheld => "UNHELD",
            DmaUnitState::NoDmaWindow => "NO_DMA_WINDOW",
            DmaUnitState::NoWidth => "NO_WIDTH",
        })
    });
    emit_u8_discriminants(out, "TAIRIX_DMA_FAULT_SIGNAL", |raw| {
        DmaFaultSignal::from_u8(raw)
            .ok()
            .map(|signal| match signal {
                DmaFaultSignal::None => "NONE",
                DmaFaultSignal::Wired => "WIRED",
                DmaFaultSignal::Message => "MESSAGE",
                DmaFaultSignal::Unheard => "UNHEARD",
                DmaFaultSignal::Requests => "REQUESTS",
            })
    });
    emit_u8_discriminants(out, "TAIRIX_DMA_TABLES", |raw| {
        DmaTables::from_u8(raw).ok().map(|tables| match tables {
            DmaTables::None => "NONE",
            DmaTables::FirstStage => "FIRST_STAGE",
            DmaTables::SecondStage => "SECOND_STAGE",
            DmaTables::Kept => "KEPT",
        })
    });
    emit_u8_discriminants(out, "TAIRIX_DMA_OWNER_STATE", |raw| {
        DmaOwnerState::from_u8(raw).ok().map(|state| match state {
            DmaOwnerState::Adopting => "ADOPTING",
            DmaOwnerState::Live => "LIVE",
            DmaOwnerState::Unadopted => "UNADOPTED",
            DmaOwnerState::Ended => "ENDED",
            DmaOwnerState::Unconfirmed => "UNCONFIRMED",
        })
    });
}

/// Emit `#define {prefix}_{NAME} ((uint8_t)Nu)` for every byte `name` decodes.
fn emit_u8_discriminants(
    out: &mut String,
    prefix: &str,
    name: impl Fn(u8) -> Option<&'static str>,
) {
    use std::fmt::Write as _;
    for raw in 0..=u8::MAX {
        if let Some(name) = name(raw) {
            let _ = writeln!(out, "#define {prefix}_{name} ((uint8_t){raw}u)");
        }
    }
}

/// Emit the account-record field bounds every directory and account
/// frame is sized by, and the password bound every prompt and wire holds:
/// the one `lib/abi` definition the databases share.
fn sysinfo_emit_account_bounds(out: &mut String) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "#define TAIRIX_MAX_USERNAME_LEN {MAX_USERNAME_LEN}u");
    let _ = writeln!(out, "#define TAIRIX_MAX_GROUPNAME_LEN {MAX_GROUPNAME_LEN}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_MAX_DISPLAY_NAME_LEN {MAX_DISPLAY_NAME_LEN}u"
    );
    let _ = writeln!(out, "#define TAIRIX_MAX_PATH_LEN {MAX_PATH_LEN}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_MAX_SUPPLEMENTARY_GIDS {MAX_SUPPLEMENTARY_GIDS}u"
    );
    let _ = writeln!(out, "#define TAIRIX_MAX_PASSWORD_LEN {MAX_PASSWORD_LEN}u");
}

/// Emit the inline-buffer capacities and the per-record packed wire sizes.
fn sysinfo_emit_record_sizes(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* Inline fixed-buffer capacities carried in the record types below. */\n");
    let _ = writeln!(out, "#define TAIRIX_PROCESS_NAME_MAX {PROCESS_NAME_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_MACHINE_ID_LEN {MACHINE_ID_LEN}u");
    let _ = writeln!(out, "#define TAIRIX_HOSTNAME_MAX {HOSTNAME_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_MOUNT_SOURCE_MAX {MOUNT_SOURCE_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_MOUNT_TARGET_MAX {MOUNT_TARGET_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_MOUNT_FSTYPE_MAX {MOUNT_FSTYPE_MAX}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_VOLUME_TITLE_MAX {}u",
        tairix_abi::driver::filesystem::VOLUME_TITLE_MAX
    );
    let _ = writeln!(out, "#define TAIRIX_VOLUME_ID_LEN {VOLUME_ID_LEN}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_MEMORY_CLASS_COUNT {MEMORY_CLASS_COUNT}u"
    );
    out.push_str("/* Mount availability carried in a mount record (uint8_t). */\n");
    let mount_availabilities = [
        ("TAIRIX_MOUNT_AVAILABLE", MountAvailability::Available),
        (
            "TAIRIX_MOUNT_UNAVAILABLE_DIRTY",
            MountAvailability::UnavailableDirty,
        ),
        (
            "TAIRIX_MOUNT_UNAVAILABLE_LOST",
            MountAvailability::UnavailableLost,
        ),
        (
            "TAIRIX_MOUNT_RECOVERY_CONFLICT",
            MountAvailability::RecoveryConflict,
        ),
        ("TAIRIX_MOUNT_DEGRADED", MountAvailability::Degraded),
        ("TAIRIX_MOUNT_RECOVERING", MountAvailability::Recovering),
        (
            "TAIRIX_MOUNT_REPLAY_UNCONFIRMED",
            MountAvailability::ReplayUnconfirmed,
        ),
        ("TAIRIX_MOUNT_UNREACHABLE", MountAvailability::Unreachable),
    ];
    for (name, state) in mount_availabilities {
        let _ = writeln!(out, "#define {name} ((uint8_t){}u)", state.as_u8());
    }
    sysinfo_emit_mount_owners(out);
    sysinfo_emit_removals(out);
    sysinfo_emit_mount_media(out);
    sysinfo_emit_account_bounds(out);
    sysinfo_emit_dma_states(out);
    out.push('\n');
    sysinfo_emit_wire_lens(out);
}

/// Emit the per-record packed wire sizes and the paging constants.
fn sysinfo_emit_wire_lens(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* Packed little-endian wire size of each sysinfo record type, in bytes. */\n");
    let wire_lens = [
        (
            "TAIRIX_SYSINFO_REQUEST_HEADER_WIRE_LEN",
            SysinfoRequestHeader::WIRE_LEN,
        ),
        ("TAIRIX_PAGE_REQUEST_WIRE_LEN", PageRequest::WIRE_LEN),
        ("TAIRIX_PROCESS_RECORD_WIRE_LEN", ProcessRecord::WIRE_LEN),
        (
            "TAIRIX_KERNEL_MEMORY_STATS_WIRE_LEN",
            KernelMemoryStats::WIRE_LEN,
        ),
        ("TAIRIX_UPTIME_WIRE_LEN", Uptime::WIRE_LEN),
        ("TAIRIX_LOAD_AVERAGE_WIRE_LEN", LoadAverage::WIRE_LEN),
        ("TAIRIX_SYSTEM_IDENTITY_WIRE_LEN", SystemIdentity::WIRE_LEN),
        ("TAIRIX_MOUNT_RECORD_WIRE_LEN", MountRecord::WIRE_LEN),
        (
            "TAIRIX_VIEW_BINDING_RECORD_WIRE_LEN",
            ViewBindingRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_VOLUME_REMOVAL_RECORD_WIRE_LEN",
            VolumeRemovalRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_RESOURCE_LIMIT_RECORD_WIRE_LEN",
            ResourceLimitRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_USER_DIRECTORY_RECORD_WIRE_LEN",
            UserDirectoryRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_GROUP_DIRECTORY_RECORD_WIRE_LEN",
            GroupDirectoryRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_SELF_ACCOUNT_RECORD_WIRE_LEN",
            SelfAccountRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_DMA_UNIT_RECORD_WIRE_LEN",
            tairix_abi::sysinfo::DmaUnitRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_DMA_GROUP_RECORD_WIRE_LEN",
            tairix_abi::sysinfo::DmaGroupRecord::WIRE_LEN,
        ),
        (
            "TAIRIX_DMA_NODE_RECORD_WIRE_LEN",
            tairix_abi::sysinfo::DmaNodeRecord::WIRE_LEN,
        ),
    ];
    for (name, len) in wire_lens {
        let _ = writeln!(out, "#define {name} {len}u");
    }
    out.push('\n');
    out.push_str("/* The `walk` of a page part of no walk. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_PAGE_REQUEST_FRESH {}u",
        PageRequest::FRESH
    );
    out.push('\n');
    out.push_str(
        "/* Byte length of a full RESOURCE_LIMITS response: one record per LimitKind. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SYSINFO_RESOURCE_LIMITS_REPORT_LEN {RESOURCE_LIMITS_REPORT_LEN}u"
    );
    out.push('\n');
}

/// The C struct mirrors of the `#[repr(C)]` System Information wire types,
/// as static text (the field names/order are part of the frozen ABI
/// view; the in-module pinning test checks the layout against `lib/abi`).
const SYSINFO_RECORD_TYPEDEFS: &str = concat!(
    "/* Envelope prefixing every sysinfo request; encoded little-endian on the wire. */\n\
         typedef struct tairix_sysinfo_request_header {\n\
         \x20   uint32_t magic;\n\
         \x20   uint16_t version;\n\
         \x20   uint16_t flags;\n\
         \x20   uint16_t query;\n\
         \x20   uint16_t reserved;\n\
         \x20   uint32_t payload_len;\n\
         } tairix_sysinfo_request_header_t;\n\n",
    "/* What every paged list query's payload begins with: skip `offset` records\n\
         * and answer at most `limit` whole ones, `limit` non-zero. `flags` is\n\
         * reserved zero. Every page of one walk names the same `walk`, distinct\n\
         * among the caller's own, and is answered from the list as the walk's\n\
         * first page read it; TAIRIX_PAGE_REQUEST_FRESH reads afresh per page.\n\
         * A walk the service let go is answered TAIRIX_E_INTERRUPTED. */\n\
         typedef struct tairix_page_request {\n\
         \x20   uint32_t offset;\n\
         \x20   uint16_t limit;\n\
         \x20   uint16_t flags;\n\
         \x20   uint32_t walk;\n\
         } tairix_page_request_t;\n\n",
    "/* One process entry. The numeric pid/parent_pid are reused across process\n\
         * lifetimes; proc_id/parent_proc_id are the kernel-attested, never-reused\n\
         * process-instance identities (correlate on those, not the numeric ids).\n\
         * `cpu` is TAIRIX_PROCESS_CPU_NONE when the process is not currently\n\
         * scheduled; `flags` carries the TAIRIX_PROCESS_FLAG_* bits; `priority` is\n\
         * the TAIRIX_SCHED_PRIORITY_* time-shared service\n\
         * level (tairix_syscall.h); cpu_time_ns is the cumulative on-CPU time and\n\
         * mem_bytes the mapped address-space size. io_bytes_read/io_bytes_written\n\
         * are the bytes this process's own file reads/writes actually transferred\n\
         * over its whole lifetime (the quantity Linux reports as rchar/wchar),\n\
         * never block-device traffic and never the byte count a caller asked for;\n\
         * both saturate at UINT64_MAX. The inline name is valid for\n\
         * name_len bytes. */\n\
         typedef struct tairix_process_record {\n\
         \x20   uint64_t pid;\n\
         \x20   uint64_t parent_pid;\n\
         \x20   uint8_t proc_id[16];\n\
         \x20   uint8_t parent_proc_id[16];\n\
         \x20   uint32_t uid;\n\
         \x20   uint32_t gid;\n\
         \x20   uint8_t state;\n\
         \x20   uint8_t cpu;\n\
         \x20   uint8_t flags;\n\
         \x20   uint32_t priority;\n\
         \x20   uint64_t cpu_time_ns;\n\
         \x20   uint64_t mem_bytes;\n\
         \x20   uint64_t io_bytes_read;\n\
         \x20   uint64_t io_bytes_written;\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t name[TAIRIX_PROCESS_NAME_MAX];\n\
         } tairix_process_record_t;\n\n",
    "/* Kernel memory statistics response. */\n\
         typedef struct tairix_kernel_memory_stats {\n\
         \x20   uint64_t total_bytes;\n\
         \x20   uint64_t free_bytes;\n\
         \x20   uint64_t kernel_heap_bytes;\n\
         \x20   uint64_t user_resident_bytes;\n\
         \x20   uint32_t page_size;\n\
         \x20   uint32_t reserved;\n\
         \x20   uint64_t class_bytes[TAIRIX_MEMORY_CLASS_COUNT];\n\
         } tairix_kernel_memory_stats_t;\n\n",
    "/* Uptime response: monotonic span since boot + wall-clock boot instant. */\n\
         typedef struct tairix_uptime {\n\
         \x20   tairix_duration64_t since_boot;\n\
         \x20   tairix_time64_t boot_time;\n\
         } tairix_uptime_t;\n\n",
    "/* Load-average response; load1/5/15 are fixed-point with\n\
         \x20  TAIRIX_SYSINFO_LOAD_FIXED_SHIFT fractional bits. */\n\
         typedef struct tairix_load_average {\n\
         \x20   uint32_t load1;\n\
         \x20   uint32_t load5;\n\
         \x20   uint32_t load15;\n\
         \x20   uint32_t runnable;\n\
         \x20   uint32_t total_tasks;\n\
         \x20   uint32_t users;\n\
         } tairix_load_average_t;\n\n",
    "/* Machine identity response; the inline hostname is valid for hostname_len bytes. */\n\
         typedef struct tairix_system_identity {\n\
         \x20   uint8_t machine_id[TAIRIX_MACHINE_ID_LEN];\n\
         \x20   uint16_t version_major;\n\
         \x20   uint16_t version_minor;\n\
         \x20   uint16_t version_patch;\n\
         \x20   uint8_t hostname_len;\n\
         \x20   uint8_t hostname[TAIRIX_HOSTNAME_MAX];\n\
         } tairix_system_identity_t;\n\n",
    "/* What a block device is: its transport (TAIRIX_BLK_TRANSPORT_*), then\n\
         * whether its medium rotates and whether it can leave the unit\n\
         * (TAIRIX_BLK_ROTATION_*, TAIRIX_BLK_REMOVABILITY_*), each with the\n\
         * evidence that established it, then the form its medium takes\n\
         * (TAIRIX_BLK_FORM_*). `rpm` is the nominal rotation rate of a rotating\n\
         * medium and zero otherwise. */\n\
         typedef struct tairix_blk_medium {\n\
         \x20   uint8_t transport;\n\
         \x20   uint8_t rotation;\n\
         \x20   uint8_t rotation_evidence;\n\
         \x20   uint8_t removability;\n\
         \x20   uint8_t removability_evidence;\n\
         \x20   uint8_t form;\n\
         \x20   uint16_t rpm;\n\
         } tairix_blk_medium_t;\n\n",
    "/* One mount-table entry. `flags` is a MountFlags bitmap (AGENTS.md sec.5.3);\n\
         * its flag bits are defined by the filesystem driver ABI. `availability` is\n\
         * a TAIRIX_MOUNT_* state (a surprise-removed volume never reads as healthy).\n\
         * `medium` is the storage medium of the block device backing the mount;\n\
         * its transport is TAIRIX_BLK_TRANSPORT_UNDECLARED when no block device\n\
         * backs it or its medium was not recognised -- never a guess.\n\
         * `usage` is the backing volume's space accounting (all-zero when none is\n\
         * known). `volume_id` is the key the volume is published under (all-zero\n\
         * when the mount has none), the key a volume_detach request names, and\n\
         * `identity` the identity its content carries: volume_id but for a twin,\n\
         * which is published under a key of its own; all-zero exactly when\n\
         * volume_id is.\n\
         * `owner` is the uid that attached a network or disk-image volume,\n\
         * TAIRIX_MOUNT_NO_OWNER for one no one owns; `volume_class` is a\n\
         * TAIRIX_VOLUME_CLASS_*; `private_to_owner` is 1 for a volume presented\n\
         * to its owner alone, which another principal is listed without its\n\
         * source or usage, else 0; `withheld` is 1 on the record so listed, whose\n\
         * empty source and all-zero usage are then unknown rather than absent;\n\
         * `source_cut` is 1 when the source is only the first bytes of a longer\n\
         * name, cut between characters to fit. `title` is the volume's own\n\
         * label: empty where its filesystem records none, and on a withheld record.\n\
         * `titled` is 1 where the volume's format takes a title a retitle can set,\n\
         * else 0, and 0 on a withheld record; `title_writes` is 1 where a retitle\n\
         * may write it now (its medium takes writes, and its volume does or its\n\
         * format writes the title apart from its files), never without `titled`.\n\
         * The inline source/target/fstype/title buffers are valid for their\n\
         * respective *_len byte counts. */\n\
         typedef struct tairix_mount_record {\n\
         \x20   uint32_t flags;\n\
         \x20   uint8_t source_len;\n\
         \x20   uint8_t target_len;\n\
         \x20   uint8_t fstype_len;\n\
         \x20   uint8_t availability;\n\
         \x20   tairix_blk_medium_t medium;\n\
         \x20   tairix_volume_stats_t usage;\n\
         \x20   uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];\n\
         \x20   uint8_t identity[TAIRIX_VOLUME_ID_LEN];\n\
         \x20   uint32_t owner;\n\
         \x20   uint8_t volume_class;\n\
         \x20   uint8_t private_to_owner;\n\
         \x20   uint8_t withheld;\n\
         \x20   uint8_t source_cut;\n\
         \x20   uint8_t source[TAIRIX_MOUNT_SOURCE_MAX];\n\
         \x20   uint8_t target[TAIRIX_MOUNT_TARGET_MAX];\n\
         \x20   uint8_t fstype[TAIRIX_MOUNT_FSTYPE_MAX];\n\
         \x20   uint8_t title_len;\n\
         \x20   uint8_t title[TAIRIX_VOLUME_TITLE_MAX];\n\
         \x20   uint8_t titled;\n\
         \x20   uint8_t title_writes;\n\
         } tairix_mount_record_t;\n\n",
    "/* One view binding: a view path (`target`), the path within an attached\n\
         * volume it shows (`subtree`, `/` for the volume's root), and the\n\
         * MountFlags it narrows that volume to. `volume_id` is the attached\n\
         * volume's, the key of its tairix_mount_record_t; a binding showing no\n\
         * volume (the /Storage catalog) has an empty subtree and an all-zero\n\
         * volume_id, and one withheld from its reader an empty subtree.\n\
         * `binder` is the uid that made a view_bind binding,\n\
         * TAIRIX_MOUNT_NO_OWNER for one the system made; `owner` is the uid that\n\
         * attached the volume it shows, TAIRIX_MOUNT_NO_OWNER for one no one owns,\n\
         * and `private_to_owner` 1 when that volume is presented to its owner\n\
         * alone. The inline target/subtree buffers are valid for their *_len byte\n\
         * counts. */\n\
         typedef struct tairix_view_binding_record {\n\
         \x20   uint32_t flags;\n\
         \x20   uint8_t target_len;\n\
         \x20   uint8_t subtree_len;\n\
         \x20   uint8_t private_to_owner;\n\
         \x20   uint8_t reserved0;\n\
         \x20   uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];\n\
         \x20   uint32_t binder;\n\
         \x20   uint32_t owner;\n\
         \x20   uint8_t target[TAIRIX_MOUNT_TARGET_MAX];\n\
         \x20   uint8_t subtree[TAIRIX_MOUNT_TARGET_MAX];\n\
         } tairix_view_binding_record_t;\n\n",
    "/* One device-backed volume whose device went away while it was attached,\n\
         * rather than being detached first: its place among the removals since\n\
         * boot, from 1; the volume's identity, the key of the\n\
         * tairix_mount_record_t it had; and what became of the writes it had not\n\
         * given its device (TAIRIX_REMOVED_WRITES_*). */\n\
         typedef struct tairix_volume_removal_record {\n\
         \x20   uint64_t sequence;\n\
         \x20   uint8_t volume_id[TAIRIX_VOLUME_ID_LEN];\n\
         \x20   uint8_t writes;\n\
         \x20   uint8_t reserved[7];\n\
         } tairix_volume_removal_record_t;\n\n",
    "/* One row of the RESOURCE_LIMITS response: a resource's effective soft/hard\n\
         * bound (a tairix_resource_limit_t) and the caller's current live usage of it.\n\
         * The full response is TAIRIX_LIMIT_KIND_COUNT records in LimitKind order. */\n\
         typedef struct tairix_resource_limit_record {\n\
         \x20   uint32_t kind;\n\
         \x20   uint32_t reserved;\n\
         \x20   tairix_resource_limit_t limit;\n\
         \x20   uint64_t usage;\n\
         } tairix_resource_limit_record_t;\n\n",
    "/* One account entry: the uid, login group and username, and nothing else\n\
         * (no credential material). The inline name is valid for name_len bytes. */\n\
         typedef struct tairix_user_directory_record {\n\
         \x20   uint32_t uid;\n\
         \x20   uint32_t primary_gid;\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t reserved[3];\n\
         \x20   uint8_t name[TAIRIX_MAX_USERNAME_LEN];\n\
         } tairix_user_directory_record_t;\n\n",
    "/* One group entry: the gid + group-name pairing, and nothing else (no\n\
         * membership list, ACL, or grant). Valid for name_len bytes. */\n\
         typedef struct tairix_group_directory_record {\n\
         \x20   uint32_t gid;\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t reserved[3];\n\
         \x20   uint8_t name[TAIRIX_MAX_GROUPNAME_LEN];\n\
         } tairix_group_directory_record_t;\n\n",
    "/* The calling principal's own account record: the identity fields a\n\
         * person is shown about themselves. Deliberately carries no capability\n\
         * grant ceiling, no account state, and no password material. */\n\
         typedef struct tairix_self_account_record {\n\
         \x20   uint32_t uid;\n\
         \x20   uint32_t primary_gid;\n\
         \x20   uint8_t gid_count;\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t display_len;\n\
         \x20   uint8_t home_len;\n\
         \x20   uint8_t shell_len;\n\
         \x20   uint32_t supplementary_gids[TAIRIX_MAX_SUPPLEMENTARY_GIDS];\n\
         \x20   uint8_t name[TAIRIX_MAX_USERNAME_LEN];\n\
         \x20   uint8_t display_name[TAIRIX_MAX_DISPLAY_NAME_LEN];\n\
         \x20   uint8_t home[TAIRIX_MAX_PATH_LEN];\n\
         \x20   uint8_t shell[TAIRIX_MAX_PATH_LEN];\n\
         } tairix_self_account_record_t;\n\n",
    "/* One DMA translation unit: its hardware-tree node, its TAIRIX_DMA_UNIT_FAMILY_*,\n\
         * TAIRIX_DMA_UNIT_STATE_*, TAIRIX_DMA_FAULT_SIGNAL_* and TAIRIX_DMA_TABLES_*,\n\
         * the owners and firmware streams it holds, and its fault counters since\n\
         * boot. */\n\
         typedef struct tairix_dma_unit_record {\n\
         \x20   uint32_t node;\n\
         \x20   uint8_t family;\n\
         \x20   uint8_t state;\n\
         \x20   uint8_t faults;\n\
         \x20   uint8_t tables;\n\
         \x20   uint32_t owners;\n\
         \x20   uint32_t firmware_streams;\n\
         \x20   uint64_t faults_recorded;\n\
         \x20   uint64_t faults_dropped;\n\
         \x20   uint64_t streams_silenced;\n\
         } tairix_dma_unit_record_t;\n\n",
    "/* One isolation group an owner holds: its unit, group and holding node, and\n\
         * the owner's TAIRIX_DMA_OWNER_STATE_* and generation. reserved0 is zero. */\n\
         typedef struct tairix_dma_group_record {\n\
         \x20   uint32_t unit;\n\
         \x20   uint32_t group;\n\
         \x20   uint32_t holder;\n\
         \x20   uint8_t state;\n\
         \x20   uint8_t reserved0[3];\n\
         \x20   uint64_t generation;\n\
         } tairix_dma_group_record_t;\n\n",
    "/* One node a unit translates for an owner: its unit and group, the owner's\n\
         * TAIRIX_DMA_OWNER_STATE_* and generation, the streams it masters through,\n\
         * and its domain's mappings and the bytes they map. The reserved fields are\n\
         * zero. */\n\
         typedef struct tairix_dma_node_record {\n\
         \x20   uint32_t node;\n\
         \x20   uint32_t unit;\n\
         \x20   uint32_t group;\n\
         \x20   uint8_t state;\n\
         \x20   uint8_t reserved0;\n\
         \x20   uint16_t streams;\n\
         \x20   uint64_t generation;\n\
         \x20   uint32_t mappings;\n\
         \x20   uint32_t reserved1;\n\
         \x20   uint64_t mapped_bytes;\n\
         } tairix_dma_node_record_t;\n\n",
);

/// Emit the driver-manifest magic / count / key-length / wire-size constants
/// (every value read from `lib/abi`).
fn driver_emit_constants(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* Magic word identifying an abi-v1 driver manifest (\"DRV1\" little-endian). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_MANIFEST_MAGIC {DRIVER_MANIFEST_MAGIC:#x}u"
    );
    out.push_str("/* Maximum number of capability identifiers a driver manifest may request. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_MANIFEST_MAX_CAPABILITIES {DRIVER_MANIFEST_MAX_CAPABILITIES}u"
    );
    out.push_str("/* Maximum number of bind-table entries a driver manifest may declare. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_MANIFEST_MAX_BIND_KEYS {DRIVER_MANIFEST_MAX_BIND_KEYS}u"
    );
    out.push_str("/* Length, in bytes, of the Ed25519 signer public key. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_SIGNER_PUBKEY_LEN {DRIVER_SIGNER_PUBKEY_LEN}u"
    );
    out.push_str("/* Length, in bytes, of the Ed25519 manifest signature. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_SIGNATURE_LEN {DRIVER_SIGNATURE_LEN}u"
    );
    out.push_str("/* Packed little-endian wire size of a driver manifest, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_MANIFEST_WIRE_LEN {}u",
        DriverManifest::WIRE_LEN
    );
    out.push_str("/* Packed little-endian wire size of one bind-table entry, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_BIND_KEY_WIRE_LEN {}u",
        DriverBindKey::WIRE_LEN
    );
    out.push('\n');

    out.push_str(
        "/* Magic word identifying an abi-v1 driver register reply (\"DRR1\" little-endian). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_REGISTER_REPLY_MAGIC {DRIVER_REGISTER_REPLY_MAGIC:#x}u"
    );
    out.push_str("/* `status` value of a successful register reply; any other value is a\n * TAIRIX_DRIVER_ERROR_* code. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_REGISTER_STATUS_OK ((int32_t){DRIVER_REGISTER_STATUS_OK})"
    );
    out.push_str("/* Packed little-endian wire size of a driver register reply, in bytes. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_REGISTER_REPLY_WIRE_LEN {}u",
        DriverRegisterReply::WIRE_LEN
    );
    out.push('\n');
}

/// Emit the [`DriverKind`] / [`BufferClass`] / [`DriverError`] discriminants
/// and the [`DriverHandle`] sentinel (every value read from `lib/abi`).
fn driver_emit_discriminants(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str("/* Driver exit statuses (int32_t): one vocabulary for every driver. */\n");
    for &exit in tairix_abi::driver::DriverExit::ALL {
        let _ = writeln!(
            out,
            "#define TAIRIX_DRIVER_EXIT_{} ((int32_t){})",
            exit.name().to_ascii_uppercase(),
            exit.code()
        );
    }
    out.push('\n');

    out.push_str(
        "/* Driver execution domain (uint8_t); IN_KERNEL additionally needs CAP_DRV_KERNEL. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_KIND_USER_SPACE ((uint8_t){}u)",
        DriverKind::UserSpace.as_u8()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_KIND_IN_KERNEL ((uint8_t){}u)",
        DriverKind::InKernel.as_u8()
    );
    out.push('\n');

    out.push_str("/* Payload sensitivity hint (uint8_t); SENSITIVE requires zero-on-free. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_BUFFER_CLASS_NON_SENSITIVE ((uint8_t){}u)",
        BufferClass::NonSensitive.as_u8()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_BUFFER_CLASS_SENSITIVE ((uint8_t){}u)",
        BufferClass::Sensitive.as_u8()
    );
    out.push('\n');

    out.push_str("/* Sentinel \"no driver handle\"; a live handle travels as a uint64_t. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_DRIVER_HANDLE_NONE ((uint64_t){}ull)",
        DriverHandle::NONE.as_u64()
    );
    out.push('\n');

    out.push_str(
        "/* Stable driver-ABI error codes (int32_t), disjoint from TAIRIX_E_* errno. */\n",
    );
    for (name, err) in DRIVER_ERROR_NAMES {
        let _ = writeln!(
            out,
            "#define TAIRIX_DRIVER_ERROR_{name} ((int32_t){})",
            err.as_i32()
        );
    }
    out.push('\n');
}

/// Emit the driver-submodule POD constants: the `VIRTIO_PCI_*` ids, the
/// [`MountFlags`] bit set, and the [`NodeId`] sentinel (every value read
/// from `lib/abi`). The Ethernet address length is `tairix_hwtree.h`'s, which
/// this header includes — one definition.
///
/// The [`MountFlags`] bits live here — not in `tairix_sysinfo.h` where the
/// `MountRecord.flags` field is a bare `uint32_t` — because the flag
/// semantics are owned by the filesystem driver ABI.
///
/// [`MountFlags`]: tairix_abi::driver::filesystem::MountFlags
/// [`NodeId`]: tairix_abi::driver::filesystem::NodeId
fn driver_emit_submodule_constants(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::driver::filesystem::{MountFlags, NodeId};
    use tairix_abi::{
        VIRTIO_PCI_CFG_COMMON, VIRTIO_PCI_CFG_DEVICE, VIRTIO_PCI_CFG_ISR, VIRTIO_PCI_CFG_NOTIFY,
        VIRTIO_PCI_CFG_PCI, VIRTIO_PCI_VENDOR_ID,
    };

    out.push_str(
        "/* PCI vendor ID assigned to virtio devices (uint16_t; virtio 1.1 sec.4.1.2). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_VIRTIO_PCI_VENDOR_ID ((uint16_t){VIRTIO_PCI_VENDOR_ID:#x}u)"
    );
    out.push_str(
        "/* virtio PCI capability `cfg_type` values (uint8_t; virtio 1.1 sec.4.1.4). */\n",
    );
    for (name, value) in [
        ("COMMON", VIRTIO_PCI_CFG_COMMON),
        ("NOTIFY", VIRTIO_PCI_CFG_NOTIFY),
        ("ISR", VIRTIO_PCI_CFG_ISR),
        ("DEVICE", VIRTIO_PCI_CFG_DEVICE),
        ("PCI", VIRTIO_PCI_CFG_PCI),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_VIRTIO_PCI_CFG_{name} ((uint8_t){value}u)"
        );
    }
    out.push('\n');

    out.push_str(
        "/* Mount-flag bitmap (uint32_t); any bit outside KNOWN_MASK is reserved and rejected. */\n",
    );
    for (name, flag) in [
        ("READ_ONLY", MountFlags::READ_ONLY),
        ("NOEXEC", MountFlags::NOEXEC),
        ("KNOWN_MASK", MountFlags::KNOWN_MASK),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_MOUNT_FLAG_{name} ((uint32_t){:#x}u)",
            flag.bits()
        );
    }
    out.push('\n');

    out.push_str("/* Sentinel \"no node\"; a live NodeId travels as a uint64_t. */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_NODE_ID_NONE ((uint64_t){}ull)",
        NodeId::NONE.raw()
    );
    out.push('\n');
}

/// Every [`WriteRefusal`], in code order: the dense run `lib/abi` decodes
/// from 1, so the set and its spellings come from the enum itself.
fn write_refusals() -> impl Iterator<Item = WriteRefusal> {
    (1..=u8::MAX).map_while(|raw| WriteRefusal::from_u8(raw).ok())
}

/// Emit the driver-submodule enum discriminants: [`DisplayFormat`],
/// [`DisplayPower`], [`NodeKind`], [`WriteRefusal`], and the driver-class
/// [`InputEventKind`] (every value read from `lib/abi`).
///
/// The driver input-event kinds are spelled `TAIRIX_INPUT_EVENT_KIND_*` to
/// stay disjoint from the windowing `TAIRIX_INPUT_KIND_*` codes in
/// `tairix_input.h`; they are different ABIs that happen to share the word
/// "input".
///
/// [`DisplayFormat`]: tairix_abi::driver::display::DisplayFormat
/// [`DisplayPower`]: tairix_abi::driver::display::DisplayPower
/// [`NodeKind`]: tairix_abi::driver::filesystem::NodeKind
/// [`InputEventKind`]: tairix_abi::driver::input::InputEventKind
fn driver_emit_submodule_discriminants(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::driver::display::{DisplayFormat, DisplayPower};
    use tairix_abi::driver::filesystem::NodeKind;
    use tairix_abi::driver::input::InputEventKind;

    out.push_str(
        "/* Display pixel encoding (uint8_t); named by the byte order of the first pixel. */\n",
    );
    for (name, fmt) in [
        ("RGBA8888", DisplayFormat::Rgba8888),
        ("BGRA8888", DisplayFormat::Bgra8888),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_DISPLAY_FORMAT_{name} ((uint8_t){}u)",
            fmt.as_u8()
        );
    }
    out.push('\n');

    out.push_str("/* Display power state (uint8_t). */\n");
    for (name, power) in [("ON", DisplayPower::On), ("OFF", DisplayPower::Off)] {
        let _ = writeln!(
            out,
            "#define TAIRIX_DISPLAY_POWER_{name} ((uint8_t){}u)",
            power.as_u8()
        );
    }
    out.push('\n');

    out.push_str("/* Filesystem node kind (uint8_t). */\n");
    let _ = writeln!(
        out,
        "#define TAIRIX_NODE_KIND_DIRECTORY ((uint8_t){}u)",
        NodeKind::Directory as u8
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_NODE_KIND_REGULAR_FILE ((uint8_t){}u)",
        NodeKind::RegularFile as u8
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_NODE_KIND_SYMLINK ((uint8_t){}u)",
        NodeKind::Symlink as u8
    );
    out.push('\n');

    out.push_str("/* Why a format will not write a volume it opened (uint8_t); no code is 0. */\n");
    for refusal in write_refusals() {
        let _ = writeln!(
            out,
            "#define TAIRIX_WRITE_REFUSAL_{} ((uint8_t){}u)",
            refusal.as_str().to_ascii_uppercase(),
            refusal.as_u8()
        );
    }
    out.push('\n');

    out.push_str(
        "/* Driver input-event kind (uint8_t); distinct from the windowing TAIRIX_INPUT_KIND_*. */\n",
    );
    for (name, kind) in [
        ("KEY", InputEventKind::Key),
        ("POINTER", InputEventKind::Pointer),
        ("SCROLL", InputEventKind::Scroll),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_INPUT_EVENT_KIND_{name} ((uint8_t){}u)",
            kind.as_u8()
        );
    }
    out.push('\n');
}

/// `tairix_driver.h` — the driver-class ABI.
///
/// `tairix_driver_manifest_t` mirrors the `#[repr(C)]` layout of
/// [`DriverManifest`] (the signed driver-manifest prefix; naturally aligned,
/// so the struct size equals the wire size), `tairix_driver_bind_key_t` mirrors
/// [`DriverBindKey`] (one bind-table entry: a `tairix_hw_match_key_t` from
/// `tairix_hwtree.h` plus the bind priority), and
/// `tairix_driver_register_reply_t`
/// mirrors [`DriverRegisterReply`] (the register-handshake outcome a spawned
/// driver process reports to its host over IPC) with its
/// `TAIRIX_DRIVER_REGISTER_REPLY_MAGIC` / `_STATUS_OK` / `_WIRE_LEN` constants.
/// Alongside them the header declares
/// the `TAIRIX_DRIVER_MANIFEST_MAGIC` / `_MAX_CAPABILITIES` / `_MAX_BIND_KEYS` /
/// `_WIRE_LEN` / `TAIRIX_DRIVER_BIND_KEY_WIRE_LEN` and
/// signer-key/signature length constants, the [`DriverKind`] / [`BufferClass`]
/// `#[repr(u8)]` and [`DriverError`] `#[repr(i32)]` discriminant sets, and the
/// [`DriverHandle`] `TAIRIX_DRIVER_HANDLE_NONE` sentinel (a live driver handle
/// travels as a `uint64_t`). The syscall-table-hash length is shared with the
/// application manifest, so the struct reuses `TAIRIX_SYSCALL_TABLE_HASH_LEN` from
/// `tairix_manifest.h` rather than re-declaring it.
///
/// The header also carries the driver-class **submodule** POD surface: the
/// `VIRTIO_PCI_*` / [`MountFlags`] / [`NodeId`] constants
/// (see [`driver_emit_submodule_constants`]), the [`DisplayFormat`] /
/// [`DisplayPower`] / [`NodeKind`] / [`InputEventKind`] discriminants (see
/// [`driver_emit_submodule_discriminants`]), and the struct mirrors in
/// [`DRIVER_SUBMODULE_TYPEDEFS`]. `NodeTimes` is built from `tairix_time64_t`, so
/// the header `#include`s `tairix_time.h`. Every numeric value and discriminant
/// is read from `lib/abi`, never re-typed; only the C spelling lives here.
///
/// [`MountFlags`]: tairix_abi::driver::filesystem::MountFlags
/// [`NodeId`]: tairix_abi::driver::filesystem::NodeId
/// [`DisplayFormat`]: tairix_abi::driver::display::DisplayFormat
/// [`DisplayPower`]: tairix_abi::driver::display::DisplayPower
/// [`NodeKind`]: tairix_abi::driver::filesystem::NodeKind
/// [`InputEventKind`]: tairix_abi::driver::input::InputEventKind
fn generate_driver() -> String {
    let mut out =
        banner("Driver-class ABI core: manifest, kinds, errors (AGENTS.md sec.8, sec.9).");
    out.push_str("#ifndef TAIRIX_DRIVER_H\n#define TAIRIX_DRIVER_H\n\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include \"tairix_hwtree.h\"\n");
    out.push_str("#include \"tairix_manifest.h\"\n");
    out.push_str("#include \"tairix_time.h\"\n\n");

    driver_emit_constants(&mut out);
    driver_emit_discriminants(&mut out);
    driver_emit_submodule_constants(&mut out);
    driver_emit_submodule_discriminants(&mut out);

    out.push_str(
        "/* Signed driver-manifest prefix; encoded little-endian on the wire. */\n\
         typedef struct tairix_driver_manifest {\n\
         \x20   uint32_t magic;\n\
         \x20   uint32_t abi_version;\n\
         \x20   uint8_t kind;\n\
         \x20   uint8_t bind_key_count;\n\
         \x20   uint16_t capability_count;\n\
         \x20   uint8_t syscall_table_hash[TAIRIX_SYSCALL_TABLE_HASH_LEN];\n\
         \x20   uint8_t signer_pubkey[TAIRIX_DRIVER_SIGNER_PUBKEY_LEN];\n\
         \x20   uint8_t signature[TAIRIX_DRIVER_SIGNATURE_LEN];\n\
         } tairix_driver_manifest_t;\n\n",
    );

    out.push_str(
        "/* One bind-table entry: a hardware-tree match key plus the manifest's\n\
         \x20* bind priority (AGENTS.md sec.18.3). bind_key_count entries follow the\n\
         \x20* capability body; all are covered by the manifest signature. */\n\
         typedef struct tairix_driver_bind_key {\n\
         \x20   uint16_t priority;\n\
         \x20   uint16_t reserved0;\n\
         \x20   tairix_hw_match_key_t key;\n\
         } tairix_driver_bind_key_t;\n\n",
    );

    out.push_str(
        "/* Outcome of a spawned driver process's register() entry, sent to the\n\
         \x20* driver host over IPC; encoded little-endian on the wire. `status` is\n\
         \x20* TAIRIX_DRIVER_REGISTER_STATUS_OK or a TAIRIX_DRIVER_ERROR_* code; `handle` is\n\
         \x20* non-zero exactly when `status` is OK (informational only — the host\n\
         \x20* mints its own unforgeable handle). */\n\
         typedef struct tairix_driver_register_reply {\n\
         \x20   uint32_t magic;\n\
         \x20   uint32_t abi_version;\n\
         \x20   int32_t status;\n\
         \x20   uint32_t reserved0;\n\
         \x20   uint64_t handle;\n\
         } tairix_driver_register_reply_t;\n\n",
    );

    out.push_str(DRIVER_SUBMODULE_TYPEDEFS);

    out.push_str("#endif /* TAIRIX_DRIVER_H */\n");
    out
}

/// The C struct mirrors of the driver-submodule `#[repr(C)]` POD types, as
/// static text. The field names/order are the frozen `abi-v1` view; the
/// in-module pinning test checks each mirror's size/align against `lib/abi`.
///
/// Every struct is the naturally-aligned in-memory layout. A type with a wire
/// encoder (`DamageRect`, `HostedConsole`) encodes exactly this layout,
/// little-endian, unlike the packed [`DriverManifest`], so the C mirror *is*
/// the layout and there is no separate `*_WIRE_LEN` macro. The
/// `BusDevice::class` field is spelled `device_class` here because `class`
/// is reserved in C++ and the umbrella header must compile under a C++
/// `extern "C"` include; only the byte layout is part of the ABI, not the
/// field name.
///
/// The error enums (`WindowError`, `MmioMapError`), the opaque arch-built
/// `MsiMessage`, the in-process policy records (`NodeSecurity`,
/// `SecurityAcl`, `SecuritySubject`) and the runtime objects (`RegisterWindow`,
/// `DmaSlab`, `PoolId`) carry no `#[repr(C)]`/explicit-primitive layout and do
/// not cross the C boundary, so — like the driver traits — they are
/// deliberately omitted.
const DRIVER_SUBMODULE_TYPEDEFS: &str = concat!(
    "/* Block-device geometry (the drivers/storage class). */\n\
         typedef struct tairix_block_geometry {\n\
         \x20   uint32_t block_size;\n\
         \x20   uint64_t block_count;\n\
         } tairix_block_geometry_t;\n\n",
    "/* Discard (TRIM/unmap) capability a block device reports. */\n\
         typedef struct tairix_discard_capability {\n\
         \x20   uint8_t supported;\n\
         \x20   uint64_t granularity_blocks;\n\
         \x20   uint64_t max_blocks_per_request;\n\
         } tairix_discard_capability_t;\n\n",
    "/* Point-in-time device-health snapshot (SMART / NVMe telemetry). */\n\
         typedef struct tairix_health_snapshot {\n\
         \x20   uint64_t power_on_hours;\n\
         \x20   uint64_t unsafe_shutdowns;\n\
         \x20   uint64_t media_errors;\n\
         \x20   uint64_t reallocated_sectors;\n\
         \x20   uint64_t pending_sectors;\n\
         \x20   uint64_t uncorrectable_sectors;\n\
         \x20   uint64_t crc_errors;\n\
         \x20   uint16_t percentage_used;\n\
         \x20   uint16_t available_spare;\n\
         \x20   uint16_t temperature_kelvin;\n\
         \x20   uint8_t critical_warning;\n\
         } tairix_health_snapshot_t;\n\n",
    "/* Identifying tuple for a discovered device (the drivers/bus class).\n\
         * `device_class` mirrors the Rust `class` field (renamed for C++). */\n\
         typedef struct tairix_bus_device {\n\
         \x20   uint32_t vendor;\n\
         \x20   uint32_t device;\n\
         \x20   uint16_t device_class;\n\
         \x20   uint16_t reserved0;\n\
         \x20   uint64_t address;\n\
         } tairix_bus_device_t;\n\n",
    "/* Active display mode (the drivers/display class); `format` is a\n\
         * TAIRIX_DISPLAY_FORMAT_*. */\n\
         typedef struct tairix_display_mode {\n\
         \x20   uint32_t width_px;\n\
         \x20   uint32_t height_px;\n\
         \x20   uint32_t stride_bytes;\n\
         \x20   uint8_t format;\n\
         } tairix_display_mode_t;\n\n",
    "/* What a display's hardware layer compositor can do. */\n\
         typedef struct tairix_accel_caps {\n\
         \x20   uint32_t max_layers;\n\
         \x20   uint32_t max_width_px;\n\
         \x20   uint32_t max_height_px;\n\
         \x20   uint8_t per_layer_opacity;\n\
         \x20   uint8_t hw_scaling;\n\
         \x20   uint8_t band_free_blend;\n\
         } tairix_accel_caps_t;\n\n",
    "/* The pointer image size a display's cursor plane shows. */\n\
         typedef struct tairix_cursor_caps {\n\
         \x20   uint32_t max_width_px;\n\
         \x20   uint32_t max_height_px;\n\
         } tairix_cursor_caps_t;\n\n",
    "/* A display driver's name for a buffer it allocated; never zero. */\n\
         typedef struct tairix_buffer_id {\n\
         \x20   uint32_t raw;\n\
         } tairix_buffer_id_t;\n\n",
    "/* A rectangle of a display mode, in pixels from its top-left: what a\n\
         * present changed, or the rows the hosted console painted\n\
         * (console_damage). */\n\
         typedef struct tairix_damage_rect {\n\
         \x20   uint32_t x;\n\
         \x20   uint32_t y;\n\
         \x20   uint32_t width_px;\n\
         \x20   uint32_t height_px;\n\
         } tairix_damage_rect_t;\n\n",
    "/* Where a display driver's device reaches the kernel console it hosts\n\
         * (console_adopt): the device address of its first pixel and its row\n\
         * stride, laid out as TAIRIX_DISPLAY_FORMAT_BGRA8888. reserved0 is zero. */\n\
         typedef struct tairix_hosted_console {\n\
         \x20   uint64_t device_addr;\n\
         \x20   uint32_t stride_bytes;\n\
         \x20   uint32_t reserved0;\n\
         } tairix_hosted_console_t;\n\n",
    "/* The four AGENTS.md sec.21 timestamps stored for a filesystem node. A\n\
         * stamp the backing format does not keep is the epoch (never a\n\
         * fabricated wall time). */\n\
         typedef struct tairix_node_times {\n\
         \x20   tairix_time64_t created;\n\
         \x20   tairix_time64_t modified;\n\
         \x20   tairix_time64_t accessed;\n\
         \x20   tairix_time64_t changed;\n\
         } tairix_node_times_t;\n\n",
    "/* Structural metadata about a filesystem node; `kind` is a TAIRIX_NODE_KIND_*.\n\
         * `nlink` counts the directory entries naming the node; `ino` is its number\n\
         * as stat reports it; `times` carries its four timestamps, read in the same\n\
         * structural read as kind/size; and `content_gen` names the version of its\n\
         * data, 0 where the volume keeps none. */\n\
         typedef struct tairix_node_info {\n\
         \x20   uint8_t kind;\n\
         \x20   uint32_t nlink;\n\
         \x20   uint64_t ino;\n\
         \x20   uint64_t size;\n\
         \x20   uint64_t allocated;\n\
         \x20   tairix_node_times_t times;\n\
         \x20   uint64_t content_gen;\n\
         } tairix_node_info_t;\n\n",
    "/* One directory entry; `node` is a NodeId (uint64_t). The entry carries the\n\
         * child's full tairix_node_info_t (including its timestamps) and the opaque\n\
         * cursor that resumes the listing after it (pass it back to read_dir with\n\
         * the entry's name; 0 starts a listing). */\n\
         typedef struct tairix_dir_entry {\n\
         \x20   uint64_t node;\n\
         \x20   tairix_node_info_t info;\n\
         \x20   uint64_t next_cursor;\n\
         } tairix_dir_entry_t;\n\n",
    "/* A mounted volume's space accounting, in whole blocks of block_size bytes.\n\
         * avail_blocks <= free_blocks <= total_blocks always holds; files/files_free\n\
         * are 0 when the format tracks no fixed inode table. in_reserve is 1 when\n\
         * the volume is down to its reserve, so an ordinary write may be refused. */\n\
         typedef struct tairix_volume_stats {\n\
         \x20   uint32_t block_size;\n\
         \x20   uint8_t in_reserve;\n\
         \x20   uint8_t reserved0[3];\n\
         \x20   uint64_t total_blocks;\n\
         \x20   uint64_t free_blocks;\n\
         \x20   uint64_t avail_blocks;\n\
         \x20   uint64_t files;\n\
         \x20   uint64_t files_free;\n\
         } tairix_volume_stats_t;\n\n",
    "/* A single input event; `kind` is a TAIRIX_INPUT_EVENT_KIND_*. */\n\
         typedef struct tairix_input_event {\n\
         \x20   uint8_t kind;\n\
         \x20   uint8_t reserved0;\n\
         \x20   uint16_t code;\n\
         \x20   int32_t value;\n\
         } tairix_input_event_t;\n\n",
    "/* A 48-bit IEEE 802 link-layer address (the drivers/network class). */\n\
         typedef struct tairix_mac_address {\n\
         \x20   uint8_t octets[TAIRIX_MAC_ADDRESS_LEN];\n\
         } tairix_mac_address_t;\n\n",
);

/// `tairix_syscall.h` — the syscall numbers and C entry-point prototypes.
fn generate_syscall() -> String {
    use std::fmt::Write as _;
    let mut out = banner("Syscall numbers and C entry-point prototypes (AGENTS.md sec.9).");
    out.push_str("#ifndef TAIRIX_SYSCALL_H\n#define TAIRIX_SYSCALL_H\n\n");
    out.push_str("#include <stdint.h>\n");
    out.push_str("#include \"tairix_rlimit.h\"\n\n");
    out.push_str("#ifdef __cplusplus\nextern \"C\" {\n#endif\n\n");

    out.push_str("/* Syscall numbers (AGENTS.md sec.9). */\n");
    let _ = writeln!(out, "#define TAIRIX_SYSCALL_MAX_ARGS {SYSCALL_MAX_ARGS}u");
    for spec in SYSCALLS {
        let _ = writeln!(
            out,
            "#define TAIRIX_SYS_{} {}u",
            spec.name.to_ascii_uppercase(),
            spec.number.as_u16()
        );
    }
    out.push('\n');
    out.push_str(
        "/* The timeout_ns, or call_post() deadline_ns, that never elapses: the wait\n\
         * lasts until it is answered. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_NO_TIMEOUT_NS ((uint64_t){NO_TIMEOUT_NS:#x}ull)"
    );
    out.push('\n');

    emit_wait_contract(&mut out);
    emit_fs_contract(&mut out);
    emit_spawn_attach_contract(&mut out);
    emit_attach_contract(&mut out);
    emit_detach_contract(&mut out);
    emit_retitle_contract(&mut out);
    emit_replay_contract(&mut out);
    emit_readdir_contract(&mut out);
    emit_dir_watch_contract(&mut out);
    emit_grant_contract(&mut out);
    emit_dma_contract(&mut out);
    emit_share_contract(&mut out);
    emit_call_contract(&mut out);
    emit_filelock_contract(&mut out);
    emit_lease_contract(&mut out);
    emit_signal_contract(&mut out);
    emit_power_contract(&mut out);
    emit_waitset_contract(&mut out);
    emit_notice_contract(&mut out);
    emit_latency_contract(&mut out);
    emit_cpufreq_contract(&mut out);

    out.push_str("/* Syscall entry points, implemented by the user-space stub library. */\n");
    for spec in SYSCALLS {
        let _ = writeln!(out, "{}", prototype(spec));
    }
    out.push('\n');

    out.push_str("#ifdef __cplusplus\n} /* extern \"C\" */\n#endif\n\n");
    out.push_str("#endif /* TAIRIX_SYSCALL_H */\n");
    out
}

/// Emit the advisory byte-range lock contract into `tairix_syscall.h`: the
/// `fs_lock()` modes and flags, the two range/wait sentinels, and the
/// `tairix_lock_conflict_t` record `fs_lock_query()` writes — every value
/// read from `lib/abi` and never re-typed.
fn emit_filelock_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::filelock;
    out.push_str(
        "/* fs_lock() / fs_lock_query() — advisory byte-range locks (AGENTS.md sec.9).\n\
         * A lock is owned by the OPEN FILE DESCRIPTION behind the descriptor, not by\n\
         * the process: a duplicated or spawn-inherited descriptor shares it, a second\n\
         * open of the same file is a separate owner that conflicts, and the lock\n\
         * releases when the last descriptor on the description closes — which a\n\
         * process exit does for all of them, so no stale lock survives a crash.\n\
         * Locks are ADVISORY: they coordinate participants who opt in and confer no\n\
         * access. Access control remains the file's owner/mode/ACL. Acquisition needs\n\
         * TAIRIX_CAP_FS_ACCESS, read access for a shared lock and write access for an\n\
         * exclusive one. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_MODE_SHARED {}u",
        filelock::LockMode::Shared.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_MODE_EXCLUSIVE {}u",
        filelock::LockMode::Exclusive.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_MODE_UNLOCK {}u",
        filelock::LockMode::Unlock.as_u32()
    );
    out.push_str(
        "/* Behaviour flags (uint32_t). Every undefined bit is reserved and rejected\n\
         * with TAIRIX_E_OUT_OF_RANGE. NONBLOCK reports TAIRIX_E_WOULD_BLOCK instead of\n\
         * waiting. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_FLAG_NONBLOCK {:#x}u",
        filelock::LockFlags::NONBLOCK.bits()
    );
    out.push_str(
        "/* A `len` of TAIRIX_LOCK_LEN_TO_END runs from `start` to the end of the\n\
         * address space, so a lock over a growing file needs no relocking. A\n\
         * `timeout_ns` of TAIRIX_NO_TIMEOUT_NS waits indefinitely. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_LEN_TO_END {}ull",
        filelock::LOCK_LEN_TO_END
    );
    out.push_str(
        "/* The record fs_lock_query() writes: the first lock that would block the\n\
         * request. Writing 0 bytes is the answer \"the request would be granted\", not\n\
         * an error. `pid` is the process whose request established the record. The\n\
         * report names holders only and reserves nothing. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOCK_CONFLICT_LEN {}u",
        filelock::LockConflict::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_lock_conflict {\n\
         \tuint32_t mode;      /* TAIRIX_LOCK_MODE_SHARED or _EXCLUSIVE */\n\
         \tuint32_t reserved;  /* zero */\n\
         \tuint64_t start;\n\
         \tuint64_t len;       /* TAIRIX_LOCK_LEN_TO_END when unbounded */\n\
         \tuint64_t pid;\n\
         } tairix_lock_conflict_t;\n",
    );
    out.push('\n');
}

/// Emit the file-lease contract into `tairix_syscall.h`: the `fs_lease()`
/// levels, the break bound, and the `tairix_lease_status_t` record
/// `fs_lease_query()` writes — every value read from `lib/abi` and never
/// re-typed.
fn emit_lease_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::lease::{LeaseLevel, LeaseStatus, LEASE_BREAK_NS};
    out.push_str(
        "/* fs_lease() / fs_lease_query() — leases on open files (plans/LEASES.md).\n\
         * A lease is held by the OPEN FILE DESCRIPTION behind the descriptor, on a\n\
         * regular file the identity it acts as owns. READ caches reads, WRITE (with\n\
         * READ) writes too, HANDLE (with READ) the open itself. Another process's\n\
         * open, a truncation, or an unlink or rename the lease leaves no room for\n\
         * waits until the holder lowers it, at most TAIRIX_LEASE_BREAK_NS, after\n\
         * which the kernel lowers it; the holder learns of the break through a wait\n\
         * set's LeaseBreak member, and acknowledges it with fs_lease() even once\n\
         * the kernel has lowered it (breaking_to then equals held). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LEASE_READ {}u",
        LeaseLevel::READ.bits()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LEASE_WRITE {}u",
        LeaseLevel::WRITE.bits()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LEASE_HANDLE {}u",
        LeaseLevel::HANDLE.bits()
    );
    let _ = writeln!(out, "#define TAIRIX_LEASE_BREAK_NS {LEASE_BREAK_NS}ull");
    let breaking = LeaseStatus {
        held: LeaseLevel::READ,
        breaking_to: Some(LeaseLevel::NONE),
    }
    .to_le_bytes();
    let flag = u32::from_le_bytes([breaking[4], breaking[5], breaking[6], breaking[7]]);
    let _ = writeln!(out, "#define TAIRIX_LEASE_STATUS_BREAKING {flag}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_LEASE_STATUS_LEN {}u",
        LeaseStatus::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_lease_status {\n\
         \tuint32_t held;         /* TAIRIX_LEASE_* bits held */\n\
         \tuint32_t flags;        /* TAIRIX_LEASE_STATUS_BREAKING while a break waits */\n\
         \tuint32_t breaking_to;  /* the level the pending break asks for */\n\
         } tairix_lease_status_t;\n",
    );
    let _ = writeln!(
        out,
        "/* One record of fs_lease_breaks(): a descriptor whose lease has a break pending. */\n\
         #define TAIRIX_LEASE_BREAK_RECORD_LEN {}u",
        tairix_abi::lease::LeaseBreakRecord::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_lease_break_record {\n\
         \tuint32_t fd;\n\
         \ttairix_lease_status_t status;\n\
         } tairix_lease_break_record_t;\n",
    );
    let shift = tairix_abi::lease::LeaseRoom {
        fd: 0,
        within: LeaseLevel::READ,
    }
    .id()
    .trailing_zeros();
    let _ = writeln!(
        out,
        "/* The id of a LeaseRoom wait-set member: room on the regular file `fd` names,\n\
         * every other process's lease on it within the TAIRIX_LEASE_* level `within`.\n\
         * A caller refused TAIRIX_E_WOULD_BLOCK for a lease waits on it, then asks\n\
         * again; at most TAIRIX_LEASE_BREAK_NS after the refusal the operation asked\n\
         * again lowers whatever is still in its way. */\n\
         #define TAIRIX_LEASE_ROOM_ID(fd, within) \\\n\
         \t((uint64_t)(uint32_t)(fd) | ((uint64_t)(uint32_t)(within) << {shift}))"
    );
    out.push('\n');
}

/// Emit the `latency_watch()` contract into `tairix_syscall.h`: the default
/// frame budget a surface declares and the bounds the kernel holds a budget
/// and its reports to, every value read from `lib/abi` and never re-typed.
fn emit_latency_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::latency;
    out.push_str(
        "/* latency_watch() — declare the calling thread's interactive frame budget in\n\
         * nanoseconds. Returns the budget actually armed: the value clamped up to\n\
         * TAIRIX_LATENCY_MIN_BUDGET_NS, or 0 on an image that compiles the diagnostics\n\
         * out. Zero is an answer, not a failure. TAIRIX_LATENCY_BUDGET_DISARM disarms\n\
         * the watch. Requires no capability. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LATENCY_DEFAULT_BUDGET_NS {}ull",
        latency::DEFAULT_FRAME_BUDGET_NS
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LATENCY_MIN_BUDGET_NS {}ull",
        latency::MIN_FRAME_BUDGET_NS
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LATENCY_BUDGET_DISARM {}ull",
        latency::BUDGET_DISARM
    );
    out.push('\n');
}

/// Emit the CPU frequency mechanism contract into `tairix_syscall.h`: the two
/// records the `cpufreq_bind()`/`cpufreq_wait()` pair exchanges, with their
/// wire lengths read from `lib/abi` and never re-typed.
///
/// A C mechanism cannot use either call without the layouts, since both take
/// a pointer to one.
fn emit_cpufreq_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::cpufreq::{CpuFreqLimits, CpuFreqTarget};
    out.push_str(
        "/* cpufreq_bind() — take the machine's CPU frequency mechanism role, declaring\n\
         * the operating range this driver can deliver. Requires TAIRIX_CAP_CPUFREQ, and\n\
         * is refused with TAIRIX_E_ALREADY_EXISTS when a mechanism is already bound: the\n\
         * machine has one clock policy. The kernel re-validates the range and refuses one\n\
         * no governor could pick from. The binding is released when the holding process\n\
         * ends, so a replacement needs no explicit unbind. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CPU_FREQ_LIMITS_LEN {}u",
        CpuFreqLimits::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_cpu_freq_limits {\n\
         \tuint64_t min_hz;\n\
         \tuint64_t max_hz;\n\
         \tuint64_t step_hz;  /* granularity the governor quantises a target to */\n\
         } tairix_cpu_freq_limits_t;\n",
    );
    out.push_str(
        "/* cpufreq_wait() — block until the governor's target differs from `last_seq`,\n\
         * then read it back. Pass 0 on the first call to be answered at once. There is no\n\
         * timeout: the kernel wakes the waiter both on a demand change and at the point\n\
         * its own decay would next move the rate. Wait on `seq` rather than on the rate:\n\
         * a mechanism does not get to apply exactly what it was asked for (firmware\n\
         * clamps and rounds), so \"block until the target equals what I applied\" would\n\
         * spin forever. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CPU_FREQ_TARGET_LEN {}u",
        CpuFreqTarget::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_cpu_freq_target {\n\
         \tuint64_t seq;        /* advances on every real change of target_hz */\n\
         \tuint64_t target_hz;\n\
         } tairix_cpu_freq_target_t;\n",
    );
    out.push('\n');
}

/// Emit the signal-call contract items into `tairix_syscall.h`: the
/// `signal()` control-signal discriminants and the `signal_intake()`
/// operations, every value read from `lib/abi` and never re-typed.
fn emit_signal_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* signal() control signals (the `signal` argument, uint32_t). 0 is reserved and\n\
         * never valid; a value outside this set is rejected with TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_CONTINUE {}u",
        Signal::Continue.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_TERMINATE {}u",
        Signal::Terminate.as_u32()
    );
    let _ = writeln!(out, "#define TAIRIX_SIGNAL_KILL {}u", Signal::Kill.as_u32());
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_INTERRUPT {}u",
        Signal::Interrupt.as_u32()
    );
    let _ = writeln!(out, "#define TAIRIX_SIGNAL_STOP {}u", Signal::Stop.as_u32());
    out.push('\n');

    out.push_str(
        "/* signal_intake() operations (the `op` argument, uint32_t). A value outside\n\
         * this set is rejected with TAIRIX_E_OUT_OF_RANGE. With the intake enabled, a\n\
         * pending observed signal is waited on through a wait-set member of kind\n\
         * TAIRIX_WAIT_SOURCE_SIGNAL (id 0) and drained with the take operation, which\n\
         * returns the drained TAIRIX_SIGNAL_* discriminant. TAIRIX_SIGNAL_KILL is never\n\
         * observable; a second termination request while one is pending undrained\n\
         * escalates to the default terminate path. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_INTAKE_OP_ENABLE {}u",
        SignalIntakeOp::Enable.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_INTAKE_OP_DISABLE {}u",
        SignalIntakeOp::Disable.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SIGNAL_INTAKE_OP_TAKE {}u",
        SignalIntakeOp::Take.as_u32()
    );
    out.push('\n');

    out.push_str(
        "/* peer_watch() operations (the `op` argument, uint32_t). A watched process\n\
         * instance's exit is waited on through a wait-set member of kind\n\
         * TAIRIX_WAIT_SOURCE_PEER_EXIT (id 0) and taken, oldest first, with the take\n\
         * operation. Watching an instance that has already exited is refused with\n\
         * TAIRIX_E_NOT_FOUND, so no exit is ever missed. */\n",
    );
    for (name, op) in [
        ("WATCH", PeerWatchOp::Watch),
        ("UNWATCH", PeerWatchOp::Unwatch),
        ("TAKE", PeerWatchOp::Take),
    ] {
        let _ = writeln!(out, "#define TAIRIX_PEER_WATCH_OP_{name} {}u", op.as_u32());
    }
    out.push('\n');

    out.push_str(
        "/* sched_set_priority() service levels (the `priority` argument, uint32_t),\n\
         * also carried in tairix_process_record.priority. 0 is reserved and never\n\
         * valid; a value outside this set is rejected with TAIRIX_E_OUT_OF_RANGE.\n\
         * The target rule mirrors signal(): an own child, else a process of the\n\
         * caller's own principal, else TAIRIX_CAP_PROC_CONTROL. Raising the level\n\
         * (toward HIGH) always requires TAIRIX_CAP_PROC_CONTROL. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SCHED_PRIORITY_HIGH {}u",
        SchedPriority::High.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SCHED_PRIORITY_NORMAL {}u",
        SchedPriority::Normal.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SCHED_PRIORITY_LOW {}u",
        SchedPriority::Low.as_u32()
    );
    out.push('\n');
}

/// Emit the power-call contract items into `tairix_syscall.h`: the
/// `system_power()` transitions, read from `lib/abi` and never re-typed.
fn emit_power_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* system_power() transitions (the `action` argument, uint32_t). 0 is reserved\n\
         * and never valid; a value outside this set is rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE. The call requires TAIRIX_CAP_SYSTEM_POWER, flushes\n\
         * every mounted volume first (a volume that will not flush abandons the\n\
         * transition and returns its error), and returns only when the transition\n\
         * was refused: TAIRIX_E_NOT_SUPPORTED on a port with no such primitive. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_POWER_ACTION_POWER_OFF {}u",
        PowerAction::PowerOff.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_POWER_ACTION_RESTART {}u",
        PowerAction::Restart.as_u32()
    );
    out.push('\n');
}

/// Emit the wait-set contract items into `tairix_syscall.h`: the
/// `waitset_ctl()` operations and member source kinds, every value read
/// from `lib/abi` and never re-typed.
fn emit_waitset_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* waitset_ctl() operations (the `op` argument, uint32_t) and member source\n\
         * kinds (the `kind` argument, uint32_t). A value outside either set is\n\
         * rejected with TAIRIX_E_OUT_OF_RANGE; every member is owner-checked against the\n\
         * calling task when it is added. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAITSET_OP_ADD {}u",
        WaitSetOp::Add.as_u32()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAITSET_OP_DEL {}u",
        WaitSetOp::Del.as_u32()
    );
    // Every wait source in the closed ABI set, discovered by walking the
    // wire values `WaitSourceKind::from_u32` accepts rather than a list
    // kept in step by hand: a hand-written list silently omitted two
    // kinds once already, and a header that does not name a source a
    // program can legally use is a broken contract.
    for value in 0.. {
        let Ok(kind) = WaitSourceKind::from_u32(value) else {
            break;
        };
        let _ = writeln!(
            out,
            "#define TAIRIX_WAIT_SOURCE_{} {}u",
            wait_source_macro_suffix(kind),
            kind.as_u32()
        );
    }
    let _ = writeln!(
        out,
        "/* waitset_wait() child-member id that observes any child. */\n\
         #define TAIRIX_WAITSET_CHILD_ANY ((uint64_t){WAITSET_CHILD_ANY:#x}ull)"
    );
    out.push('\n');
}

/// The C macro suffix naming `kind`, as `TAIRIX_WAIT_SOURCE_<suffix>`.
///
/// Exhaustive on purpose: adding a wait source to the ABI must fail to
/// compile here until it is named, so the generated header can never
/// again fall behind the enum it is generated from.
const fn wait_source_macro_suffix(kind: WaitSourceKind) -> &'static str {
    match kind {
        WaitSourceKind::Endpoint => "ENDPOINT",
        WaitSourceKind::Irq => "IRQ",
        WaitSourceKind::Child => "CHILD",
        WaitSourceKind::SeatInput => "SEAT_INPUT",
        WaitSourceKind::Port => "PORT",
        WaitSourceKind::Stream => "STREAM",
        WaitSourceKind::Signal => "SIGNAL",
        WaitSourceKind::File => "FILE",
        WaitSourceKind::CallReply => "CALL_REPLY",
        WaitSourceKind::SystemNotice => "SYSTEM_NOTICE",
        WaitSourceKind::PortRoom => "PORT_ROOM",
        WaitSourceKind::StreamRoom => "STREAM_ROOM",
        WaitSourceKind::PeerExit => "PEER_EXIT",
        WaitSourceKind::DirWatch => "DIR_WATCH",
        WaitSourceKind::Foreground => "FOREGROUND",
        WaitSourceKind::HardwareTree => "HARDWARE_TREE",
        WaitSourceKind::ConsoleDamage => "CONSOLE_DAMAGE",
        WaitSourceKind::LeaseBreak => "LEASE_BREAK",
        WaitSourceKind::LeaseRoom => "LEASE_ROOM",
    }
}

/// Emit the system-notice contract items into `tairix_syscall.h`: the topic
/// each `notice_read()` / `notice_publish()` names, its exact payload length,
/// and the payload ceiling — every value read from `lib/abi` and never
/// re-typed.
fn emit_notice_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* System notice topics (the `topic` argument of notice_read() and\n\
         * notice_publish(), uint32_t) and each topic's exact payload length. A topic\n\
         * outside the set, or a length that is not the topic's own, is rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE / TAIRIX_E_LENGTH_OUT_OF_RANGE. Publishing is\n\
         * authorised per topic: the desktop topic admits only the holder of a seat's\n\
         * live display lease, the audio topics only the process bound to the audio\n\
         * service's endpoint, the network topic only the one bound to the network\n\
         * stack's, and every kernel-owned topic admits nobody. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_NOTICE_PAYLOAD_MAX {NOTICE_PAYLOAD_MAX}u"
    );
    // Walked from the wire values `NoticeTopic::from_u32` accepts rather than
    // a list kept in step by hand, exactly as the wait sources are.
    for value in 0.. {
        let Ok(topic) = NoticeTopic::from_u32(value) else {
            break;
        };
        let suffix = notice_topic_macro_suffix(topic);
        let _ = writeln!(
            out,
            "#define TAIRIX_NOTICE_TOPIC_{suffix} {}u",
            topic.as_u32()
        );
        let _ = writeln!(
            out,
            "#define TAIRIX_NOTICE_PAYLOAD_LEN_{suffix} {}u",
            topic.payload_len()
        );
    }
    out.push('\n');
}

/// The C macro suffix naming `topic`, as `TAIRIX_NOTICE_TOPIC_<suffix>`.
///
/// Exhaustive on purpose: adding a topic to the ABI must fail to compile here
/// until it is named, so the generated header can never fall behind the enum
/// it is generated from.
const fn notice_topic_macro_suffix(topic: NoticeTopic) -> &'static str {
    match topic {
        NoticeTopic::Desktop => "DESKTOP",
        NoticeTopic::Mounts => "MOUNTS",
        NoticeTopic::MemoryPressure => "MEMORY_PRESSURE",
        NoticeTopic::DisplayLease => "DISPLAY_LEASE",
        NoticeTopic::AudioCapture => "AUDIO_CAPTURE",
        NoticeTopic::AudioDevices => "AUDIO_DEVICES",
        NoticeTopic::Network => "NETWORK",
        NoticeTopic::DisplayOutput => "DISPLAY_OUTPUT",
        NoticeTopic::CueAuthority => "CUE_AUTHORITY",
        NoticeTopic::Configuration => "CONFIGURATION",
        NoticeTopic::Services => "SERVICES",
        NoticeTopic::Wireless => "WIRELESS",
    }
}

/// Emit the filesystem-call contract items into `tairix_syscall.h`: the flag
/// bits, modes, masks and bounds the `fs_*()` calls take, every value read
/// from `lib/abi` and never re-typed.
fn emit_fs_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::{FD_CWD, FS_PATH_MAX, FS_SYMLINK_MAX, STD_STREAM_COUNT};
    out.push_str(
        "/* A path call takes 1..=TAIRIX_FS_PATH_MAX bytes of path, and fs_symlink() a\n\
         * target of 1..=TAIRIX_FS_SYMLINK_MAX. A relative path resolves from the\n\
         * directory or catalog its dirfd holds, or from the caller's working directory\n\
         * when dirfd is TAIRIX_FD_CWD; an absolute path ignores dirfd. A new descriptor\n\
         * is numbered from TAIRIX_STD_STREAM_COUNT up, and never TAIRIX_FD_CWD. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_FS_PATH_MAX {FS_PATH_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_FS_SYMLINK_MAX {FS_SYMLINK_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_STD_STREAM_COUNT {STD_STREAM_COUNT}u");
    let _ = writeln!(out, "#define TAIRIX_FD_CWD {FD_CWD:#x}u");
    out.push('\n');

    emit_fs_call_flags(out);
    emit_fs_name_flags(out);
    emit_fs_records(out);
    emit_times_records(out);
    emit_fs_values(out);
}

/// Emit the flag words of the calls that act on one node: `fs_chdir()`,
/// `fs_set_mode()`, `fs_set_owner()` and `fs_access()`, and `fs_open()`.
fn emit_fs_call_flags(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::{Access, AtFlags};
    out.push_str(
        "/* fs_chdir() / fs_set_mode() / fs_set_owner() / fs_access() flag bits\n\
         * (uint32_t). Every undefined bit is reserved and rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE. NO_FOLLOW acts on a final symbolic link itself, and\n\
         * fs_chdir() rejects it with TAIRIX_E_OUT_OF_RANGE. EMPTY_PATH acts on the node\n\
         * dirfd holds (the fchdir(), fchmod() and fchown() spelling) and names no\n\
         * path: a non-NULL path is rejected with TAIRIX_E_OUT_OF_RANGE and a non-zero\n\
         * path_len with TAIRIX_E_LENGTH_OUT_OF_RANGE. Without it a NULL path is\n\
         * rejected with TAIRIX_E_BAD_ALIGNMENT and an empty one with\n\
         * TAIRIX_E_LENGTH_OUT_OF_RANGE. */\n",
    );
    for (name, flag) in [
        ("NO_FOLLOW", AtFlags::NO_FOLLOW),
        ("EMPTY_PATH", AtFlags::EMPTY_PATH),
    ] {
        let _ = writeln!(out, "#define TAIRIX_AT_FLAG_{name} {:#x}u", flag.bits());
    }
    out.push('\n');

    out.push_str(
        "/* fs_access() request bits (uint32_t), POSIX access()'s values; 0 asks only\n\
         * whether the node can be reached. Any other bit is rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE. What the node grants is still refused for WRITE through\n\
         * a read-only mount (TAIRIX_E_READ_ONLY) and for EXEC of a regular file through\n\
         * a noexec one (TAIRIX_E_PERMISSION_DENIED). */\n",
    );
    for (name, bit) in [
        ("READ", Access::READ),
        ("WRITE", Access::WRITE),
        ("EXEC", Access::EXEC),
    ] {
        let _ = writeln!(out, "#define TAIRIX_ACCESS_{name} {:#x}u", bit.bits());
    }
    out.push('\n');

    out.push_str(
        "/* fs_open() flag bits (uint32_t). Every undefined bit is reserved and rejected\n\
         * with TAIRIX_E_OUT_OF_RANGE, as is a combination the contract forbids (TRUNCATE/\n\
         * APPEND without WRITE, EXCLUSIVE without CREATE, DIRECTORY with WRITE, and\n\
         * CREATE|DIRECTORY without EXCLUSIVE or with READ). CREATE|DIRECTORY|EXCLUSIVE\n\
         * makes a directory and returns it open with neither READ nor WRITE, and an\n\
         * EXCLUSIVE create never follows a final symbolic link. An open with neither\n\
         * READ nor WRITE is a resolve-only handle. NONBLOCK starts a break of a\n\
         * lease in the open's way and fails TAIRIX_E_WOULD_BLOCK rather than wait. */\n",
    );
    for (name, flag) in [
        ("READ", OpenFlags::READ),
        ("WRITE", OpenFlags::WRITE),
        ("CREATE", OpenFlags::CREATE),
        ("TRUNCATE", OpenFlags::TRUNCATE),
        ("APPEND", OpenFlags::APPEND),
        ("DIRECTORY", OpenFlags::DIRECTORY),
        ("EXCLUSIVE", OpenFlags::EXCLUSIVE),
        ("NO_FOLLOW", OpenFlags::NO_FOLLOW),
        ("NONBLOCK", OpenFlags::NONBLOCK),
    ] {
        let _ = writeln!(out, "#define TAIRIX_OPEN_FLAG_{name} {:#x}u", flag.bits());
    }
    out.push('\n');
}

/// Emit the flag words of the calls that change a name: `fs_unlink()`,
/// `fs_link()` and `fs_rename()`.
fn emit_fs_name_flags(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* fs_unlink() flag bits (uint32_t). Every undefined bit is reserved and rejected\n\
         * with TAIRIX_E_OUT_OF_RANGE. 0 removes the named file or (empty) directory; with\n\
         * the DIRECTORY bit the removal succeeds only when the name is an (empty)\n\
         * directory (the atomic rmdir posture) and a non-directory is refused with\n\
         * TAIRIX_E_NOT_A_DIRECTORY. EXPECT_NODE removes the name only while it names the\n\
         * node the tairix_node_expect_t at `expect` names, and EXPECT_UNCHANGED only\n\
         * while that node is also unchanged; otherwise the call fails with\n\
         * TAIRIX_E_STALE and removes nothing. At most one of the two is set, and\n\
         * `expect` is NULL exactly when neither is. NONBLOCK starts the break of a\n\
         * lease in the way and fails TAIRIX_E_WOULD_BLOCK rather than wait. */\n",
    );
    for (name, flag) in [
        ("DIRECTORY", UnlinkFlags::DIRECTORY),
        ("EXPECT_NODE", UnlinkFlags::EXPECT_NODE),
        ("EXPECT_UNCHANGED", UnlinkFlags::EXPECT_UNCHANGED),
        ("NONBLOCK", UnlinkFlags::NONBLOCK),
    ] {
        let _ = writeln!(out, "#define TAIRIX_UNLINK_FLAG_{name} {:#x}u", flag.bits());
    }
    out.push('\n');

    out.push_str(
        "/* fs_link() flag bits (uint32_t). Every undefined bit is reserved and rejected\n\
         * with TAIRIX_E_OUT_OF_RANGE. 0 is POSIX link(): neither operand's final\n\
         * component is followed, so the node that gains a name is the one spelled. With\n\
         * the FOLLOW bit the existing name's final symbolic link is resolved and the new\n\
         * name is given to what it names (the linkat(AT_SYMLINK_FOLLOW) posture). The new\n\
         * name is never followed under either. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LINK_FLAG_FOLLOW {:#x}u",
        LinkFlags::FOLLOW.bits()
    );
    out.push('\n');

    out.push_str(
        "/* fs_rename() flag bits (uint32_t). Every undefined bit is reserved and rejected\n\
         * with TAIRIX_E_OUT_OF_RANGE. 0 is POSIX rename(): an existing destination is\n\
         * replaced. With the NO_REPLACE bit the move is refused with\n\
         * TAIRIX_E_ALREADY_EXISTS when the destination names any entry but the source's\n\
         * own, decided under the volume's lock (the renameat2(RENAME_NOREPLACE) posture).\n\
         * With EXPECT_NODE the source moves only while it names the node the\n\
         * tairix_node_expect_t at `expect` names, else the call fails with\n\
         * TAIRIX_E_STALE; `expect` is NULL exactly when EXPECT_NODE is clear. NONBLOCK\n\
         * starts the break of a lease in the way and fails TAIRIX_E_WOULD_BLOCK\n\
         * rather than wait. */\n",
    );
    for (name, flag) in [
        ("NO_REPLACE", RenameFlags::NO_REPLACE),
        ("EXPECT_NODE", RenameFlags::EXPECT_NODE),
        ("NONBLOCK", RenameFlags::NONBLOCK),
    ] {
        let _ = writeln!(out, "#define TAIRIX_RENAME_FLAG_{name} {:#x}u", flag.bits());
    }
    out.push('\n');
}

/// Emit the records a name call reads: one name, and what it expects of the
/// node it acts on.
fn emit_fs_records(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::{NodeExpect, PathAt};
    out.push_str(
        "/* One name of fs_rename() or fs_link(): `len` bytes of path at the address\n\
         * `path`, resolved from `dirfd` as fs_open() resolves a path. A length outside\n\
         * 1..=TAIRIX_FS_PATH_MAX is rejected with TAIRIX_E_LENGTH_OUT_OF_RANGE and a\n\
         * zero address with TAIRIX_E_BAD_ALIGNMENT. Encoded little-endian. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_PATH_AT_LEN {}u", PathAt::WIRE_LEN);
    out.push_str(
        "typedef struct tairix_path_at {\n\
         \x20   uint32_t dirfd;\n\
         \x20   uint32_t len;\n\
         \x20   uint64_t path;\n\
         } tairix_path_at_t;\n\n",
    );

    out.push_str(
        "/* What fs_unlink() and fs_rename() expect of the node they act on, every field\n\
         * as fs_stat() reports it, the node's volume and its number there first. An\n\
         * expectation of the node alone sets `volume` and `node` and leaves every\n\
         * other field 0, else the call is rejected with TAIRIX_E_OUT_OF_RANGE; a\n\
         * stamp's nanoseconds at or above one second are rejected with\n\
         * TAIRIX_E_TIMESTAMP_OUT_OF_RANGE. Encoded little-endian. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_NODE_EXPECT_LEN {}u",
        NodeExpect::WIRE_LEN
    );
    out.push_str(
        "typedef struct tairix_node_expect {\n\
         \x20   uint8_t volume[16];\n\
         \x20   uint64_t node;\n\
         \x20   uint64_t content_gen;\n\
         \x20   uint64_t size;\n\
         \x20   int64_t modified_secs;\n\
         \x20   int64_t changed_secs;\n\
         \x20   uint32_t modified_nanos;\n\
         \x20   uint32_t changed_nanos;\n\
         } tairix_node_expect_t;\n\n",
    );
}

/// Emit the record `fs_set_times()` reads, and the words it answers.
fn emit_times_records(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::{StampChange, TimesChange, TimesKept};
    out.push_str(
        "/* fs_set_times() record: how each of a node's access and modification times\n\
         * changes. TAIRIX_STAMP_KEEP leaves it, TAIRIX_STAMP_NOW stamps the wall\n\
         * clock and TAIRIX_STAMP_AT sets the instant beside it, which is zero for the\n\
         * other two. TAIRIX_TIMES_NEAREST in `flags` holds an instant the volume cannot keep\n\
         * as the nearest it can, rather than failing with\n\
         * TAIRIX_E_TIMESTAMP_OUT_OF_RANGE. `reserved` is zero. Encoded\n\
         * little-endian. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_TIMES_CHANGE_LEN {}u",
        TimesChange::WIRE_LEN
    );
    for (name, word) in [
        ("KEEP", StampChange::KEEP_WORD),
        ("NOW", StampChange::NOW_WORD),
        ("AT", StampChange::AT_WORD),
    ] {
        let _ = writeln!(out, "#define TAIRIX_STAMP_{name} {word}u");
    }
    let _ = writeln!(
        out,
        "#define TAIRIX_TIMES_NEAREST {:#x}u",
        TimesChange::NEAREST
    );
    out.push_str(
        "typedef struct tairix_times_change {\n\
         \x20   int64_t accessed_secs;\n\
         \x20   int64_t modified_secs;\n\
         \x20   uint32_t accessed_nanos;\n\
         \x20   uint32_t modified_nanos;\n\
         \x20   uint32_t accessed_how;\n\
         \x20   uint32_t modified_how;\n\
         \x20   uint32_t flags;\n\
         \x20   uint32_t reserved;\n\
         } tairix_times_change_t;\n",
    );
    out.push_str(
        "/* fs_set_times() answers: every instant kept as given, or at least one as\n\
         * the nearest the volume holds. */\n",
    );
    for (name, kept) in [
        ("EXACTLY", TimesKept::Exactly),
        ("NEAREST", TimesKept::Nearest),
    ] {
        let _ = writeln!(out, "#define TAIRIX_TIMES_KEPT_{name} {}u", kept.as_u64());
    }
    out.push('\n');
}

/// Emit the value words, masks and bounds of the remaining calls.
fn emit_fs_values(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::FS_OWNER_UNCHANGED;
    out.push_str(
        "/* fs_realpath() mode (uint32_t). The three readings are alternatives, so this is\n\
         * one value rather than bits, and any other value is rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE. EXISTING requires every component to exist, FINAL lets\n\
         * the last one be absent, and MISSING lets any of them be. All three resolve\n\
         * identically otherwise. */\n",
    );
    for (name, mode) in [
        ("EXISTING", RealpathMode::Existing),
        ("FINAL", RealpathMode::Final),
        ("MISSING", RealpathMode::Missing),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_REALPATH_MODE_{name} {}u",
            mode.as_u32()
        );
    }
    out.push('\n');

    out.push_str(
        "/* fs_seek_region() region kind (uint32_t): DATA finds the next byte the volume\n\
         * stores, HOLE the next byte of a hole; a file's end always begins one. Any\n\
         * other value is rejected with TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    for (name, region) in [("DATA", SeekRegion::Data), ("HOLE", SeekRegion::Hole)] {
        let _ = writeln!(
            out,
            "#define TAIRIX_SEEK_REGION_{name} {}u",
            region.as_u32()
        );
    }
    out.push('\n');

    out.push_str(
        "/* Permission-bit mask of the `mode` argument (uint32_t) fs_set_mode(),\n\
         * fs_open() and fs_mkdir() take: the owner/group/other rwx triads plus the\n\
         * setuid/setgid/sticky bits. A mode carrying any higher bit (a file-type bit,\n\
         * say) is rejected with TAIRIX_E_OUT_OF_RANGE, never silently masked. A create\n\
         * is born with its mode less the caller's file mode creation mask, and\n\
         * fs_open() rejects a non-zero mode without TAIRIX_OPEN_FLAG_CREATE. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_FS_MODE_MASK {FS_MODE_MASK:#x}u");
    out.push('\n');

    out.push_str(
        "/* fs_set_owner() owner or group (uint32_t) that leaves that field as it is. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_FS_OWNER_UNCHANGED {FS_OWNER_UNCHANGED:#x}u"
    );
    out.push('\n');

    out.push_str(
        "/* fs_umask() mask (uint32_t): the permission bits the caller's creates\n\
         * withhold, at most TAIRIX_FS_UMASK_BITS, or TAIRIX_FS_UMASK_QUERY to read the\n\
         * mask without changing it; any other value is rejected with\n\
         * TAIRIX_E_OUT_OF_RANGE. The call returns the mask held before. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_FS_UMASK_BITS {FS_UMASK_BITS:#x}u");
    let _ = writeln!(out, "#define TAIRIX_FS_UMASK_QUERY {FS_UMASK_QUERY:#x}u");
    out.push('\n');

    out.push_str(
        "/* fs_attr_*() bounds: an extended-attribute key (a `namespace.rest`\n\
         * lib/fsmeta-grammar key) carries 1..=TAIRIX_FS_ATTR_KEY_MAX bytes, and a value\n\
         * at most TAIRIX_FS_ATTR_VALUE_MAX opaque bytes; a call outside either bound is\n\
         * rejected with TAIRIX_E_LENGTH_OUT_OF_RANGE before any copy. An absent\n\
         * attribute reads as TAIRIX_E_NO_DATA (a value may be empty, so absence is\n\
         * never an empty read), and a mount whose on-disk format stores no\n\
         * attributes answers every fs_attr_*() call with TAIRIX_E_NOT_SUPPORTED. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_FS_ATTR_KEY_MAX {FS_ATTR_KEY_MAX}u");
    let _ = writeln!(out, "#define TAIRIX_FS_ATTR_VALUE_MAX {FS_ATTR_VALUE_MAX}u");
    out.push('\n');
}

/// Emit the directory-watch contract items into `tairix_syscall.h`: the
/// latency and buffer bounds and the batch layout `fs_watch_read()` writes,
/// every value read from `lib/abi`.
fn emit_dir_watch_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* fs_watch() / fs_watch_read(). A watch is armed with a latency of at most\n\
         * TAIRIX_DIR_WATCH_LATENCY_MAX_NS and drained into a buffer of at least\n\
         * TAIRIX_DIR_CHANGE_BATCH_MIN_BUFFER bytes. A batch is a header of\n\
         * TAIRIX_DIR_CHANGE_BATCH_HEADER_LEN bytes - status, flags, two zero bytes, a\n\
         * little-endian uint32_t record count - then that many records: a PRESENT tag\n\
         * and one fs_readdir() record (TAIRIX_DIR_ENTRY_HEADER_LEN bytes and the name),\n\
         * an ARRIVED tag and one such record for a name made, linked or renamed into\n\
         * the directory since the last drain, or an ABSENT tag, a little-endian\n\
         * uint16_t name length and the name. RESCAN asks for an fs_readdir() of the\n\
         * whole directory; GONE ends the watch. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_WATCH_LATENCY_MAX_NS {DIR_WATCH_LATENCY_MAX_NS}ull"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_BATCH_HEADER_LEN {}u",
        DirChangeBatch::HEADER_LEN
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_BATCH_MIN_BUFFER {}u",
        DirChangeBatch::MIN_BUFFER
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_BATCH_FLAG_MORE {:#x}u",
        DirChangeBatch::MORE
    );
    for (name, status) in [
        ("CHANGES", DirWatchStatus::Changes),
        ("RESCAN", DirWatchStatus::Rescan),
        ("GONE", DirWatchStatus::Gone),
    ] {
        let _ = writeln!(
            out,
            "#define TAIRIX_DIR_WATCH_STATUS_{name} {}u",
            status as u8
        );
    }
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_PRESENT {}u",
        DirChange::PRESENT
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_ABSENT {}u",
        DirChange::ABSENT
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_CHANGE_ARRIVED {}u",
        DirChange::ARRIVED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_DIR_ENTRY_HEADER_LEN {}u",
        DirEntry::HEADER_LEN
    );
    out.push('\n');
}

/// Emit the `fs_readdir()` contract into `tairix_syscall.h`: the per-call
/// fill bound and where a batch starts, read from `lib/abi`.
fn emit_readdir_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* fs_readdir() reads a directory a batch at a time from the open description's\n\
         * position: whole records of at most TAIRIX_READDIR_BATCH_MAX bytes per call,\n\
         * 0 at the end. `from` is NEXT, or START to restart the listing. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_READDIR_BATCH_MAX {READDIR_BATCH_MAX}u");
    for (name, from) in [("NEXT", ReaddirFrom::Next), ("START", ReaddirFrom::Start)] {
        let _ = writeln!(out, "#define TAIRIX_READDIR_FROM_{name} {}u", from.as_u32());
    }
    out.push('\n');
}

/// Emit the `fd_grant()` contract items into `tairix_syscall.h`: the write
/// ceiling that passes on the grantor's own reach and the flags, read from
/// `lib/abi`.
fn emit_grant_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* fd_grant() write_ceiling that passes on the grantor's own reach: unbounded\n\
         * for a file it opened itself, what it was handed for one it was delegated.\n\
         * A writable file refuses a zero ceiling, so its reach is always asked for:\n\
         * a stated bound, or this. A pipe end has no extent and takes zero. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_GRANT_EXTENT_INHERIT ((uint64_t){GRANT_EXTENT_INHERIT:#x}ull)"
    );
    out.push_str(
        "/* fd_grant() flag that delegates only a regular file: a pipe end, a link\n\
         * or anything else no document is fails with TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_GRANT_FILE_ONLY ((uint64_t){GRANT_FILE_ONLY:#x}ull)"
    );
    out.push_str(
        "/* fd_grant() flag that delegates a directory as a capability to what lies\n\
         * beneath it: every path named through it stays beneath and acts as the\n\
         * grantor. A zero ceiling changes nothing there; any other bounds each file\n\
         * written. Anything but a directory fails with TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_GRANT_SUBTREE ((uint64_t){GRANT_SUBTREE:#x}ull)"
    );
    out.push('\n');
}

/// Emit the `shm_create_dma()` access and caching values into `tairix_syscall.h`.
fn emit_dma_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::driver::{DmaAccess, DmaCaching};
    out.push_str(
        "/* shm_create_dma() access: what the device may do to the region. A region\n\
         * the device may only read needs a unit translating it, and is refused\n\
         * TAIRIX_E_NOT_SUPPORTED otherwise; any other value TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    for access in DmaAccess::ALL {
        let name = match access {
            DmaAccess::Read => "READ",
            DmaAccess::ReadWrite => "READ_WRITE",
        };
        let _ = writeln!(out, "#define TAIRIX_DMA_ACCESS_{name} {}u", access.as_u32());
    }
    out.push_str(
        "/* shm_create_dma() caching: how every process that maps the region reaches it,\n\
         * where the device snoops no cache. Coherent, past the caches; settled, through\n\
         * them, each side seeing what the other wrote once shm_sync() settled it. Any\n\
         * other value is refused TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    for caching in DmaCaching::ALL {
        let name = match caching {
            DmaCaching::Coherent => "COHERENT",
            DmaCaching::Settled => "SETTLED",
        };
        let _ = writeln!(
            out,
            "#define TAIRIX_DMA_CACHING_{name} {}u",
            caching.as_u32()
        );
    }
    out.push('\n');
}

/// Emit the `shm_grant()` and `shm_grant_to()` terms into `tairix_syscall.h`.
fn emit_share_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::ShareTerms;
    out.push_str(
        "/* shm_grant() and shm_grant_to() terms (uint32_t): what the recipient may do\n\
         * with the region. OPEN maps it, and passes it on on any terms; LENT maps it\n\
         * nowhere, and passes it on as DEVICE alone; DEVICE maps it into a device whose\n\
         * traffic is translated, and passes it to nobody. A caller passes on no more\n\
         * than it holds; any other value is refused TAIRIX_E_OUT_OF_RANGE. */\n",
    );
    for terms in ShareTerms::ALL {
        let name = match terms {
            ShareTerms::Open => "OPEN",
            ShareTerms::Lent => "LENT",
            ShareTerms::Device => "DEVICE",
        };
        let _ = writeln!(out, "#define TAIRIX_SHARE_TERMS_{name} {}u", terms.as_u32());
    }
    out.push('\n');
}

/// Emit the call contract items into `tairix_syscall.h`: the `call_post()`
/// deadline that never passes and the `call_reap()` ticket that names no call,
/// read from `lib/abi`.
fn emit_call_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* call_reap() ticket that names no call: reaping it takes nothing and\n\
         * answers whether the endpoint can still answer (-BrokenPipe once gone). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_CALL_TICKET_NONE ((uint64_t){CALL_TICKET_NONE:#x}ull)"
    );
    out.push('\n');
}

/// Emit the `wait()` contract items into `tairix_syscall.h`: the flag bits
/// and the typed `tairix_wait_status_t` record the syscall writes through its
/// status pointer, every value read from `lib/abi` and never re-typed.
fn emit_wait_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* wait() flag bits (uint32_t). Every undefined bit is reserved and must be zero;\n\
         * with the NONBLOCK bit set, wait() polls and returns TAIRIX_E_WOULD_BLOCK when a\n\
         * matching child has nothing to report; with the STOPPED bit set, wait() also\n\
         * reports a child freshly stopped by TAIRIX_SIGNAL_STOP, without reaping it. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAIT_FLAG_NONBLOCK {:#x}u",
        WaitFlags::NONBLOCK.bits()
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAIT_FLAG_STOPPED {:#x}u",
        WaitFlags::STOPPED.bits()
    );
    out.push('\n');

    out.push_str(
        "/* The typed record wait() writes through its status pointer: kind names the\n\
         * event (exited => value is the exit code; stopped => value is the stopping\n\
         * TAIRIX_SIGNAL_* discriminant); 0 and every other kind are reserved. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAIT_STATUS_KIND_EXITED {}u",
        tairix_abi::WAIT_STATUS_KIND_EXITED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_WAIT_STATUS_KIND_STOPPED {}u",
        tairix_abi::WAIT_STATUS_KIND_STOPPED
    );
    out.push_str(
        "typedef struct tairix_wait_status {\n\
         \x20   uint32_t kind;\n\
         \x20   int32_t value;\n\
         } tairix_wait_status_t;\n",
    );
    out.push('\n');

    out.push_str(
        "/* Reserved load-failure exit statuses (a tairix_wait_status_t.value when kind is\n\
         * EXITED). A spawn() returns once the child is ADMITTED, not once it is LOADED, so\n\
         * a load failure the child discovers on its own task surfaces as one of these\n\
         * exit statuses rather than as a spawn() error. They sit in a high reserved band\n\
         * well above the small codes a program passes to exit(), so a parent can tell a\n\
         * loader refusal apart from an ordinary exit: NOT_FOUND (missing or unreadable\n\
         * bundle), UNVERIFIED (bad signature / content or interface hash), MALFORMED\n\
         * (un-parseable or unfit image), OOM (out of memory building the image). */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_NOT_FOUND ((int32_t){})",
        tairix_abi::LOAD_NOT_FOUND
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_UNVERIFIED ((int32_t){})",
        tairix_abi::LOAD_UNVERIFIED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_MALFORMED ((int32_t){})",
        tairix_abi::LOAD_MALFORMED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_LOAD_OOM ((int32_t){})",
        tairix_abi::LOAD_OOM
    );
    out.push_str(
        "/* The exit status of a child the kernel killed for a fault it could not\n\
         * resolve: 128 + SIGSEGV, so a reaped crash never reads as a clean exit. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_FAULT_EXIT_STATUS ((int32_t){})",
        tairix_abi::FAULT_EXIT_STATUS
    );
    out.push_str(
        "/* The exit status of a program that ended because an allocation it could\n\
         * not do without failed: 128 + SIGABRT, so a parent can tell memory running\n\
         * out from a fault or a bug, and may ask again once memory is freed. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_OOM_EXIT_STATUS ((int32_t){})",
        tairix_abi::OOM_EXIT_STATUS
    );
    out.push_str(
        "/* The exit status of a program that ended because an allocation it could\n\
         * not do without would have passed its own memory bound: asking again\n\
         * under the same bound fails the same way. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_MEMORY_BOUND_EXIT_STATUS ((int32_t){})",
        tairix_abi::MEMORY_BOUND_EXIT_STATUS
    );
    out.push('\n');
}

/// Every spawn attach-block flag by its C name.
const SPAWN_FLAGS: [(&str, u64); 4] = [
    ("SANDBOX", tairix_abi::SPAWN_FLAG_SANDBOX),
    ("FOREGROUND", tairix_abi::SPAWN_FLAG_FOREGROUND),
    ("DRAWING", tairix_abi::SPAWN_FLAG_DRAWING),
    ("SEAT", tairix_abi::SPAWN_FLAG_SEAT),
];

/// Emit the `spawn()` attach-block contract items into `tairix_syscall.h`:
/// the version/length constants, the per-descriptor wire kinds, the session
/// selector kinds, and the typed `tairix_spawn_attach_t` block the syscall's
/// `attach` pointer names
/// (`plans/SPAWN.md` SP10), every value read from `lib/abi` and never
/// re-typed. Every Tier-1 target is little-endian, so the packed C struct
/// written in native order is exactly the encoded block the kernel parses.
fn emit_spawn_attach_contract(out: &mut String) {
    use std::fmt::Write as _;
    out.push_str(
        "/* spawn() attach block: the child's credential, base console, and one wire per\n\
         * standard descriptor (fd 0..3). Pass NULL/0 for full inherit. Every wire kind\n\
         * other than the values below (including 0) is reserved and refused; a HANDLE\n\
         * wire names a descriptor of the CALLER'S OWN open table (a file, resource, or\n\
         * pipe end), owner-checked kernel-side before any child state exists. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SPAWN_ATTACH_VERSION {}u",
        tairix_abi::SPAWN_ATTACH_VERSION
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_SPAWN_ATTACH_LEN {}u",
        tairix_abi::SPAWN_ATTACH_LEN
    );
    out.push_str(
        "/* Attach-block flags. SANDBOX starts the child as a minimum-capability\n\
         * parser sandbox: empty capability set, closed syscall allow-list, and\n\
         * every wire must be CLOSED or HANDLE (nothing ambient flows in). A\n\
         * sandbox child is private to its spawner: only a wait naming its pid\n\
         * reaps it, never a wait for any child. FOREGROUND hands the child the\n\
         * terminal behind the spawner's stdin before it can run, as\n\
         * tairix_sys_console_foreground would after the spawn; it needs the\n\
         * same authority, and is refused beside SANDBOX. DRAWING marks a\n\
         * SANDBOX handed a share as the drawing sandbox, which runs a\n\
         * screensaver and nothing else. SEAT gives the login session the child\n\
         * founds the seat named in seat, so every process of it and nobody else\n\
         * may take it with tairix_sys_display_acquire; it needs\n\
         * TAIRIX_CAP_SEAT_ADMIN, a named target_uid and a NEW session. Any\n\
         * reserved flag bit is refused. */\n",
    );
    for (name, value) in SPAWN_FLAGS {
        let _ = writeln!(out, "#define TAIRIX_SPAWN_FLAG_{name} {value}u");
    }
    let _ = writeln!(
        out,
        "#define TAIRIX_FD_WIRE_INHERIT {}u",
        tairix_abi::FD_WIRE_KIND_INHERIT
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_FD_WIRE_INHERIT_SLOT {}u",
        tairix_abi::FD_WIRE_KIND_INHERIT_SLOT
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_FD_WIRE_CLOSED {}u",
        tairix_abi::FD_WIRE_KIND_CLOSED
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_FD_WIRE_HANDLE {}u",
        tairix_abi::FD_WIRE_KIND_HANDLE
    );
    out.push_str(
        "/* Session selector: which session the child belongs to. A session ends,\n\
         * with every session nested in it, when the process it is anchored at\n\
         * dies. INHERIT: the caller's own session. NEW: a new session anchored at\n\
         * the child, nested in the one anchored at the caller. ANCHORED: the\n\
         * session anchored at the caller. JOIN: the session of the live process\n\
         * instance in session_instance, which must lie within the caller's own.\n\
         * Every other kind (including 0), a non-zero session_reserved, an\n\
         * instance on any kind but JOIN, and a JOIN naming the all-zero instance\n\
         * are refused. A parser-sandbox spawn must be ANCHORED. */\n",
    );
    for (name, value) in [
        ("INHERIT", tairix_abi::SPAWN_SESSION_INHERIT),
        ("NEW", tairix_abi::SPAWN_SESSION_NEW),
        ("ANCHORED", tairix_abi::SPAWN_SESSION_ANCHORED),
        ("JOIN", tairix_abi::SPAWN_SESSION_JOIN),
    ] {
        let _ = writeln!(out, "#define TAIRIX_SPAWN_SESSION_{name} {value}u");
    }
    out.push_str(
        "/* Lowered limits: bit k of limits_mask lowers the child's limit of\n\
         * TAIRIX_LIMIT_KIND k to limits[k], intersected with what it inherits, so a\n\
         * spawn can narrow its child but never widen it. A bit at or past\n\
         * TAIRIX_LIMIT_KIND_COUNT, a non-zero limits_reserved, a byte under a clear\n\
         * bit, and a limit whose soft bound exceeds its hard one are refused. A\n\
         * SANDBOX spawn must lower ADDRESS_SPACE_BYTES and THREADS to finite hard\n\
         * bounds. */\n",
    );
    out.push_str(
        "/* Spawn share: a SANDBOX spawn naming a non-zero share is handed the\n\
         * shared region of that id the caller holds a live grant for, which the\n\
         * child maps once with tairix_sys_share_map: the region it writes its\n\
         * output into, or a DRAWING one's frame. A share on any other spawn is\n\
         * refused. */\n",
    );
    out.push_str(
        "/* Given seat: the seat the SEAT flag gives; zero, the boot seat's own id,\n\
         * without the flag. */\n",
    );
    out.push_str(
        "/* Working directory: a tairix_path_at_t naming the directory the child\n\
         * starts in, resolved as the child from where the path starts for the\n\
         * caller and refused with the resolution's error when the child may not\n\
         * search it; all zero shares the caller's. A SANDBOX spawn names none. */\n",
    );
    out.push_str(
        "typedef struct tairix_fd_wire {\n\
         \x20   uint32_t kind;\n\
         \x20   uint32_t value;\n\
         } tairix_fd_wire_t;\n\
         typedef struct tairix_spawn_attach {\n\
         \x20   uint32_t version;\n\
         \x20   uint32_t target_uid;\n\
         \x20   uint64_t console;\n\
         \x20   uint64_t flags;\n\
         \x20   tairix_fd_wire_t wires[4];\n\
         \x20   uint32_t session;\n\
         \x20   uint32_t session_reserved;\n\
         \x20   uint8_t session_instance[16];\n\
         \x20   uint32_t limits_mask;\n\
         \x20   uint32_t limits_reserved;\n",
    );
    let _ = writeln!(
        out,
        "    tairix_resource_limit_t limits[{}];",
        tairix_abi::LimitKind::COUNT
    );
    out.push_str(
        "    uint64_t share;\n    uint64_t seat;\n    tairix_path_at_t working_directory;\n} tairix_spawn_attach_t;\n\n",
    );
}

/// Emit the attach frame `image_attach()` and `fsserve_attach()` share, then
/// the replies they write, every value read from `lib/abi`. The head and both
/// replies are naturally aligned with no padding, so on the little-endian
/// Tier-1 targets each struct's bytes are the encoding the kernel decodes.
fn emit_attach_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::fsserve::FSSERVE_VERSION;
    use tairix_abi::imageattach::{
        IMAGE_ATTACH_FLAG_ADOPT, IMAGE_ATTACH_FLAG_EXPECTS, IMAGE_ATTACH_FLAG_WRITABLE,
        IMAGE_ATTACH_MAX, IMAGE_ATTACH_VERSION, IMAGE_NO_DIRECTORY,
    };
    use tairix_abi::netattach::{
        ATTACH_FLAG_READ_ONLY, ATTACH_HEAD_LEN, NETWORK_ATTACH_MAX, PRESENTATION_EXPLICIT,
        PRESENTATION_PRIVATE, PRESENTATION_SHARED,
    };
    use tairix_abi::volume::{VolumeFsType, VOLUME_NAME_MAX};
    out.push_str(
        "/* The frame image_attach() and fsserve_attach() take: a tairix_attach_head_t,\n\
         * name_len bytes of the catalog name, then target_len bytes of the directory\n\
         * the volume is also bound at, and nothing after. An image attach's version\n\
         * is TAIRIX_IMAGE_ATTACH_VERSION and a network attach's TAIRIX_FSSERVE_VERSION;\n\
         * an attach with no name is named by the kernel. `presentation` is a\n\
         * TAIRIX_PRESENTATION_*, and uid, gid, dir_mode and file_mode are zero but\n\
         * for EXPLICIT. A network attach may set TAIRIX_ATTACH_FLAG_READ_ONLY and\n\
         * has `own` zero. An image attach may set READ_ONLY or\n\
         * TAIRIX_IMAGE_ATTACH_FLAG_WRITABLE, not both, and\n\
         * TAIRIX_IMAGE_ATTACH_FLAG_EXPECTS, which makes `own` a set of\n\
         * 1u << TAIRIX_VOLUME_FS_* bits naming the filesystems the file must hold one\n\
         * of; without it `own` is zero. `pad` is zero. TAIRIX_IMAGE_ATTACH_FLAG_ADOPT\n\
         * takes up a volume of the file attached already, one as writable as the\n\
         * attach asks, for the caller's login session too. Anything else is\n\
         * refused. image_attach()'s last argument is a descriptor of the directory\n\
         * holding the image, or TAIRIX_IMAGE_NO_DIRECTORY. */\n",
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_IMAGE_ATTACH_VERSION {IMAGE_ATTACH_VERSION}u"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_IMAGE_NO_DIRECTORY {IMAGE_NO_DIRECTORY:#x}u"
    );
    let _ = writeln!(out, "#define TAIRIX_FSSERVE_VERSION {FSSERVE_VERSION}u");
    let _ = writeln!(out, "#define TAIRIX_ATTACH_HEAD_LEN {ATTACH_HEAD_LEN}u");
    let _ = writeln!(out, "#define TAIRIX_IMAGE_ATTACH_MAX {IMAGE_ATTACH_MAX}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_NETWORK_ATTACH_MAX {NETWORK_ATTACH_MAX}u"
    );
    let _ = writeln!(out, "#define TAIRIX_VOLUME_NAME_MAX {VOLUME_NAME_MAX}u");
    for (name, value) in [
        ("TAIRIX_PRESENTATION_PRIVATE", PRESENTATION_PRIVATE),
        ("TAIRIX_PRESENTATION_SHARED", PRESENTATION_SHARED),
        ("TAIRIX_PRESENTATION_EXPLICIT", PRESENTATION_EXPLICIT),
    ] {
        let _ = writeln!(out, "#define {name} ((uint8_t){value}u)");
    }
    for (name, value) in [
        ("TAIRIX_ATTACH_FLAG_READ_ONLY", ATTACH_FLAG_READ_ONLY),
        (
            "TAIRIX_IMAGE_ATTACH_FLAG_EXPECTS",
            IMAGE_ATTACH_FLAG_EXPECTS,
        ),
        (
            "TAIRIX_IMAGE_ATTACH_FLAG_WRITABLE",
            IMAGE_ATTACH_FLAG_WRITABLE,
        ),
        ("TAIRIX_IMAGE_ATTACH_FLAG_ADOPT", IMAGE_ATTACH_FLAG_ADOPT),
    ] {
        let _ = writeln!(out, "#define {name} ((uint8_t){value:#x}u)");
    }
    emit_u8_discriminants(out, "TAIRIX_VOLUME_FS", |raw| {
        VolumeFsType::from_u8(raw).ok().map(|fs| match fs {
            VolumeFsType::ARXFS => "ARXFS",
            VolumeFsType::Ext4 => "EXT4",
            VolumeFsType::Fat32 => "FAT32",
            VolumeFsType::Iso9660 => "ISO9660",
            VolumeFsType::Udf => "UDF",
            VolumeFsType::Adfs => "ADFS",
            VolumeFsType::Affs => "AFFS",
            VolumeFsType::Zip => "ZIP",
            VolumeFsType::Tar => "TAR",
            VolumeFsType::Gzip => "GZIP",
            VolumeFsType::Bzip2 => "BZIP2",
            VolumeFsType::Spark => "SPARK",
            VolumeFsType::ArcFs => "ARCFS",
            VolumeFsType::Rar => "RAR",
            VolumeFsType::Dfs => "DFS",
            VolumeFsType::Squash => "SQUASH",
        })
    });
    out.push_str(
        "typedef struct tairix_attach_head {\n\
         \x20   uint16_t version;\n\
         \x20   uint8_t presentation;\n\
         \x20   uint8_t flags;\n\
         \x20   uint32_t uid;\n\
         \x20   uint32_t gid;\n\
         \x20   uint16_t dir_mode;\n\
         \x20   uint16_t file_mode;\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t pad;\n\
         \x20   uint16_t target_len;\n\
         \x20   uint32_t own;\n\
         } tairix_attach_head_t;\n\n",
    );
    emit_attach_replies(out);
}

/// Emit the frame `volume_detach()` takes, its length and mode values read
/// from `lib/abi` and the modes spelled by an exhaustive match, so a mode
/// added there fails this build until it is named here.
fn emit_detach_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::volume::{DetachMode, VOLUME_DETACH_LEN, VOLUME_ID_LEN, VOLUME_LEFT_IN_USE};
    let _ = writeln!(
        out,
        "/* The frame volume_detach() takes: the {VOLUME_ID_LEN}-byte identity an attach\n\
         \x20* reply names, then one TAIRIX_VOLUME_DETACH_* mode byte. LOST forces a\n\
         \x20* volume recorded lost and is PLAIN for any other; IDLE is PLAIN, but a\n\
         \x20* volume still in use is left as it is, answered TAIRIX_VOLUME_LEFT_IN_USE\n\
         \x20* where PLAIN refuses it. */"
    );
    let _ = writeln!(out, "#define TAIRIX_VOLUME_DETACH_LEN {VOLUME_DETACH_LEN}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_VOLUME_LEFT_IN_USE {VOLUME_LEFT_IN_USE}u"
    );
    emit_u8_discriminants(out, "TAIRIX_VOLUME_DETACH", |raw| {
        DetachMode::from_u8(raw).ok().map(|mode| match mode {
            DetachMode::Plain => "PLAIN",
            DetachMode::Force => "FORCE",
            DetachMode::Lost => "LOST",
            DetachMode::Idle => "IDLE",
        })
    });
    out.push('\n');
}

/// Emit the frame `volume_retitle()` takes, its bound read from `lib/abi`.
fn emit_retitle_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::volume::{VOLUME_ID_LEN, VOLUME_RETITLE_MAX_LEN};
    let _ = writeln!(
        out,
        "/* The frame volume_retitle() takes: the {VOLUME_ID_LEN}-byte key a mount record\n\
         \x20* names, one length byte, then that many bytes of UTF-8 with no control\n\
         \x20* character, at most TAIRIX_VOLUME_TITLE_MAX; none clears it. */"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_VOLUME_RETITLE_MAX_LEN {VOLUME_RETITLE_MAX_LEN}u"
    );
    out.push('\n');
}

/// Emit the frame `volume_replay()` takes, its length and answers read from
/// `lib/abi` and the answers spelled by an exhaustive match, so an answer
/// added there fails this build until it is named here.
fn emit_replay_contract(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::volume::{ReplayAnswer, VOLUME_ID_LEN, VOLUME_REPLAY_LEN};
    let _ = writeln!(
        out,
        "/* The frame volume_replay() takes: the {VOLUME_ID_LEN}-byte key a mount record\n\
         \x20* awaiting an answer names, then one TAIRIX_VOLUME_REPLAY_* byte. The mount\n\
         \x20* authority answers for any such volume, the process holding the seat for\n\
         \x20* a removable one. */"
    );
    let _ = writeln!(out, "#define TAIRIX_VOLUME_REPLAY_LEN {VOLUME_REPLAY_LEN}u");
    emit_u8_discriminants(out, "TAIRIX_VOLUME_REPLAY", |raw| {
        ReplayAnswer::from_u8(raw).ok().map(|answer| match answer {
            ReplayAnswer::Write => "WRITE",
            ReplayAnswer::Discard => "DISCARD",
        })
    });
    out.push('\n');
}

/// Emit the replies `fsserve_attach()` and `image_attach()` write.
fn emit_attach_replies(out: &mut String) {
    use std::fmt::Write as _;
    use tairix_abi::imageattach::ImageRefusal;
    use tairix_abi::netattach::{
        ATTACH_OUTCOME_ATTACHED, ATTACH_OUTCOME_LEN, ATTACH_OUTCOME_NAME_REFUSED,
        ATTACH_OUTCOME_TARGET_REFUSED, ATTACH_REPLY_FLAG_READ_ONLY, ATTACH_REPLY_LEN,
        IMAGE_ATTACH_OUTCOME_ALREADY_ATTACHED, IMAGE_ATTACH_OUTCOME_REFUSED,
    };
    use tairix_abi::volume::{VOLUME_ID_LEN, VOLUME_NAME_MAX};
    out.push_str(
        "/* What an attach answers: the volume's identity, which a detach names, and\n\
         * the name it took in /Storage, valid for name_len bytes; `flags` holds\n\
         * TAIRIX_ATTACH_REPLY_FLAG_READ_ONLY for a volume that takes no writes.\n\
         * fsserve_attach() and image_attach() each write one within a\n\
         * tairix_attach_outcome_t whose `outcome` is a TAIRIX_ATTACH_OUTCOME_*, or\n\
         * from image_attach() alone a TAIRIX_IMAGE_ATTACH_OUTCOME_*: a REFUSED one\n\
         * names a TAIRIX_IMAGE_REFUSAL_*, a TARGET_REFUSED one in `refused_errno` the\n\
         * TAIRIX_E_* the directory the volume was also to be shown at refused it\n\
         * with, and a NAME_REFUSED one there the TAIRIX_E_* the name asked for it\n\
         * was refused with, each leaving `volume` zero and nothing attached, though\n\
         * a volume a TARGET_REFUSED image attach mounted first stays until the\n\
         * system takes it out where the caller was being killed or the volume was\n\
         * in use, a retry being refused TAIRIX_E_BUSY until then, and a refused\n\
         * network attach leaves its offer to be attached again; every field an\n\
         * outcome does not name is zero. */\n",
    );
    let _ = writeln!(out, "#define TAIRIX_ATTACH_REPLY_LEN {ATTACH_REPLY_LEN}u");
    let _ = writeln!(
        out,
        "#define TAIRIX_ATTACH_REPLY_FLAG_READ_ONLY ((uint8_t){ATTACH_REPLY_FLAG_READ_ONLY:#x}u)"
    );
    let _ = writeln!(
        out,
        "#define TAIRIX_ATTACH_OUTCOME_LEN {ATTACH_OUTCOME_LEN}u"
    );
    for (name, value) in [
        ("TAIRIX_ATTACH_OUTCOME_ATTACHED", ATTACH_OUTCOME_ATTACHED),
        (
            "TAIRIX_IMAGE_ATTACH_OUTCOME_ALREADY_ATTACHED",
            IMAGE_ATTACH_OUTCOME_ALREADY_ATTACHED,
        ),
        (
            "TAIRIX_IMAGE_ATTACH_OUTCOME_REFUSED",
            IMAGE_ATTACH_OUTCOME_REFUSED,
        ),
        (
            "TAIRIX_ATTACH_OUTCOME_TARGET_REFUSED",
            ATTACH_OUTCOME_TARGET_REFUSED,
        ),
        (
            "TAIRIX_ATTACH_OUTCOME_NAME_REFUSED",
            ATTACH_OUTCOME_NAME_REFUSED,
        ),
    ] {
        let _ = writeln!(out, "#define {name} ((uint8_t){value}u)");
    }
    for raw in 0..=u8::MAX {
        if let Ok(refusal) = ImageRefusal::from_u8(raw) {
            let _ = writeln!(
                out,
                "#define TAIRIX_IMAGE_REFUSAL_{} ((uint8_t){raw}u)",
                refusal.as_str().to_ascii_uppercase()
            );
        }
    }
    let _ = write!(
        out,
        "typedef struct tairix_attach_reply {{\n\
         \x20   uint8_t volume_id[{VOLUME_ID_LEN}];\n\
         \x20   uint8_t name_len;\n\
         \x20   uint8_t flags;\n\
         \x20   uint8_t reserved0[6];\n\
         \x20   uint8_t name[{VOLUME_NAME_MAX}];\n\
         }} tairix_attach_reply_t;\n\
         typedef struct tairix_attach_outcome {{\n\
         \x20   uint8_t outcome;\n\
         \x20   uint8_t refusal;\n\
         \x20   uint8_t reserved0[2];\n\
         \x20   int32_t refused_errno;\n\
         \x20   tairix_attach_reply_t volume;\n\
         }} tairix_attach_outcome_t;\n\n"
    );
}

/// `tairix_abi.h` — the umbrella header that includes every module header.
fn generate_umbrella() -> String {
    use std::fmt::Write as _;
    let mut out = banner(
        "Umbrella header: the whole abi-v1 C surface in one include.\n\
         * Each syscall is exported by the user-space stub library under the\n\
         * symbol `tairix_sys_<name>` (e.g. `tairix_sys_ipc_send`); link against\n\
         * that library to call the kernel from a non-Rust program.",
    );
    out.push_str("#ifndef TAIRIX_ABI_H\n#define TAIRIX_ABI_H\n\n");
    out.push_str("/* ABI version this header set describes (AGENTS.md sec.9). */\n");
    let _ = writeln!(out, "#define TAIRIX_ABI_VERSION {ABI_VERSION_V1}u\n");
    out.push_str("#include \"tairix_error.h\"\n");
    out.push_str("#include \"tairix_capability.h\"\n");
    out.push_str("#include \"tairix_time.h\"\n");
    out.push_str("#include \"tairix_random.h\"\n");
    out.push_str("#include \"tairix_log.h\"\n");
    out.push_str("#include \"tairix_rlimit.h\"\n");
    out.push_str("#include \"tairix_memory.h\"\n");
    out.push_str("#include \"tairix_hwtree.h\"\n");
    out.push_str("#include \"tairix_ipc.h\"\n");
    out.push_str("#include \"tairix_stdinfo.h\"\n");
    out.push_str("#include \"tairix_manifest.h\"\n");
    out.push_str("#include \"tairix_input.h\"\n");
    out.push_str("#include \"tairix_appinfo.h\"\n");
    out.push_str("#include \"tairix_rxe.h\"\n");
    out.push_str("#include \"tairix_process.h\"\n");
    out.push_str("#include \"tairix_sysinfo.h\"\n");
    out.push_str("#include \"tairix_driver.h\"\n");
    out.push_str("#include \"tairix_syscall.h\"\n\n");
    out.push_str("#endif /* TAIRIX_ABI_H */\n");
    out
}

/// Generate the full C ABI header set from the `lib/abi` source of truth.
///
/// The output is deterministic: the same workspace always produces the same
/// bytes for every file, which is what lets [`check_sync`] use a
/// byte-for-byte comparison as a drift guard.
#[must_use]
pub fn generate_all() -> Vec<GeneratedHeader> {
    vec![
        GeneratedHeader {
            file_name: "tairix_error.h",
            body: generate_error(),
        },
        GeneratedHeader {
            file_name: "tairix_capability.h",
            body: generate_capability(),
        },
        GeneratedHeader {
            file_name: "tairix_time.h",
            body: generate_time(),
        },
        GeneratedHeader {
            file_name: "tairix_random.h",
            body: generate_random(),
        },
        GeneratedHeader {
            file_name: "tairix_log.h",
            body: generate_log(),
        },
        GeneratedHeader {
            file_name: "tairix_rlimit.h",
            body: generate_rlimit(),
        },
        GeneratedHeader {
            file_name: "tairix_memory.h",
            body: generate_memory(),
        },
        GeneratedHeader {
            file_name: "tairix_hwtree.h",
            body: generate_hwtree(),
        },
        GeneratedHeader {
            file_name: "tairix_ipc.h",
            body: generate_ipc(),
        },
        GeneratedHeader {
            file_name: "tairix_stdinfo.h",
            body: generate_stdinfo(),
        },
        GeneratedHeader {
            file_name: "tairix_manifest.h",
            body: generate_manifest(),
        },
        GeneratedHeader {
            file_name: "tairix_input.h",
            body: generate_input(),
        },
        GeneratedHeader {
            file_name: "tairix_appinfo.h",
            body: generate_appinfo(),
        },
        GeneratedHeader {
            file_name: "tairix_rxe.h",
            body: generate_rxe(),
        },
        GeneratedHeader {
            file_name: "tairix_process.h",
            body: generate_process(),
        },
        GeneratedHeader {
            file_name: "tairix_sysinfo.h",
            body: generate_sysinfo(),
        },
        GeneratedHeader {
            file_name: "tairix_driver.h",
            body: generate_driver(),
        },
        GeneratedHeader {
            file_name: "tairix_syscall.h",
            body: generate_syscall(),
        },
        GeneratedHeader {
            file_name: "tairix_abi.h",
            body: generate_umbrella(),
        },
    ]
}

/// Verify that every committed header matches freshly generated output.
///
/// `include_dir` points at the committed header directory (callers default it
/// to [`DEFAULT_INCLUDE_DIR`]). A missing or stale header is a hard error
/// directing the developer to `cargo xtask c-header --write`.
pub fn check_sync(workspace_root: &Path, include_dir: &Path) -> Result<(), String> {
    for header in generate_all() {
        let path = include_dir.join(header.file_name);
        let rel = relative(workspace_root, &path);
        let on_disk = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "c-header: `{rel}` is missing; run `cargo xtask c-header --write` \
                     to generate it from lib/abi (AGENTS.md sec.9)."
                ));
            }
            Err(err) => return Err(format!("c-header: cannot read {rel}: {err}")),
        };
        if on_disk != header.body {
            return Err(format!(
                "c-header: `{rel}` is out of date with the lib/abi source of truth; \
                 run `cargo xtask c-header --write` and commit the result \
                 (AGENTS.md sec.2.2, sec.9)."
            ));
        }
    }
    Ok(())
}

/// Regenerate every committed header in `include_dir`, creating it if needed.
pub fn write(workspace_root: &Path, include_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(include_dir).map_err(|e| {
        format!(
            "c-header: cannot create {}: {e}",
            relative(workspace_root, include_dir)
        )
    })?;
    for header in generate_all() {
        let path = include_dir.join(header.file_name);
        std::fs::write(&path, header.body).map_err(|e| {
            format!(
                "c-header: cannot write {}: {e}",
                relative(workspace_root, &path)
            )
        })?;
    }
    Ok(())
}

fn relative(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi::SYSCALL_NAME_MAX;

    fn workspace_root() -> std::path::PathBuf {
        // CARGO_MANIFEST_DIR points at tools/xtask; the workspace root is
        // its great-grandparent (matches abi_check.rs).
        let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.pop(); // tools
        p.pop(); // workspace
        p
    }

    fn body(file_name: &str) -> String {
        generate_all()
            .into_iter()
            .find(|h| h.file_name == file_name)
            .map_or_else(|| panic!("missing header {file_name}"), |h| h.body)
    }

    #[test]
    fn generation_is_deterministic() {
        for (a, b) in generate_all().iter().zip(generate_all().iter()) {
            assert_eq!(a.file_name, b.file_name);
            assert_eq!(a.body, b.body);
        }
    }

    #[test]
    fn umbrella_includes_every_module_header() {
        let h = body("tairix_abi.h");
        assert!(h.contains("#ifndef TAIRIX_ABI_H"), "guard present");
        assert!(h.contains("#define TAIRIX_ABI_VERSION 1u"), "version macro");
        for module in [
            "tairix_error.h",
            "tairix_capability.h",
            "tairix_time.h",
            "tairix_random.h",
            "tairix_log.h",
            "tairix_rlimit.h",
            "tairix_memory.h",
            "tairix_hwtree.h",
            "tairix_ipc.h",
            "tairix_stdinfo.h",
            "tairix_manifest.h",
            "tairix_input.h",
            "tairix_appinfo.h",
            "tairix_rxe.h",
            "tairix_process.h",
            "tairix_sysinfo.h",
            "tairix_driver.h",
            "tairix_syscall.h",
        ] {
            assert!(
                h.contains(&format!("#include \"{module}\"")),
                "umbrella must include {module}: {h}"
            );
        }
    }

    #[test]
    fn error_header_has_codes() {
        let h = body("tairix_error.h");
        assert!(h.contains("#ifndef TAIRIX_ERROR_H"), "guard present");
        assert!(h.contains("#define TAIRIX_E_PERMISSION_DENIED 6"), "errno");
    }

    #[test]
    fn capability_header_has_ids() {
        let h = body("tairix_capability.h");
        assert!(h.contains("#ifndef TAIRIX_CAPABILITY_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("#define TAIRIX_CAP_USER_ADMIN ((uint16_t)5u)"),
            "capability id carries its canonical uint16_t type: {h}"
        );
    }

    /// The `fs_attr_*()` bounds are read from `lib/abi`, never hardcoded.
    #[test]
    fn syscall_header_carries_the_fs_attr_bounds() {
        let h = generate_syscall();
        assert!(
            h.contains(&format!(
                "#define TAIRIX_FS_ATTR_KEY_MAX {FS_ATTR_KEY_MAX}u"
            )),
            "fs_attr key bound: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_FS_ATTR_VALUE_MAX {FS_ATTR_VALUE_MAX}u"
            )),
            "fs_attr value bound: {h}"
        );
    }

    /// The listing's batch bound and start words are read from `lib/abi`, so
    /// a C caller resumes and restarts exactly as the kernel reads them.
    #[test]
    fn syscall_header_carries_the_readdir_contract() {
        let h = generate_syscall();
        for line in [
            format!("#define TAIRIX_READDIR_BATCH_MAX {READDIR_BATCH_MAX}u"),
            String::from("#define TAIRIX_READDIR_FROM_NEXT 0u"),
            String::from("#define TAIRIX_READDIR_FROM_START 1u"),
        ] {
            assert!(h.contains(&line), "{line} missing: {h}");
        }
        assert!(
            h.contains("tairix_sys_fs_readdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);"),
            "fs_readdir takes its start: {h}"
        );
    }

    /// The directory-watch batch layout is read from `lib/abi`, so a C
    /// consumer parses exactly what the kernel writes.
    #[test]
    fn syscall_header_carries_the_dir_watch_layout() {
        let h = generate_syscall();
        for line in [
            format!("#define TAIRIX_DIR_WATCH_LATENCY_MAX_NS {DIR_WATCH_LATENCY_MAX_NS}ull"),
            format!(
                "#define TAIRIX_DIR_CHANGE_BATCH_MIN_BUFFER {}u",
                DirChangeBatch::MIN_BUFFER
            ),
            format!(
                "#define TAIRIX_DIR_ENTRY_HEADER_LEN {}u",
                DirEntry::HEADER_LEN
            ),
            String::from("#define TAIRIX_DIR_WATCH_STATUS_GONE 2u"),
            String::from("#define TAIRIX_DIR_CHANGE_ABSENT 1u"),
        ] {
            assert!(h.contains(&line), "{line} missing: {h}");
        }
        assert!(
            h.contains("uint64_t tairix_sys_fs_watch_read(uint32_t a0, void * a1, uintptr_t a2);")
        );
    }

    /// The no-timeout value every timed syscall takes is defined once, read
    /// from `lib/abi`.
    #[test]
    fn syscall_header_defines_no_timeout_once() {
        let h = body("tairix_syscall.h");
        let define = format!("#define TAIRIX_NO_TIMEOUT_NS ((uint64_t){NO_TIMEOUT_NS:#x}ull)");
        assert_eq!(h.matches(&define).count(), 1, "{h}");
    }

    /// Every filesystem flag word the header publishes is read from
    /// `lib/abi` rather than re-typed, and each call's prototype carries its
    /// `uint32_t` flags slot — so a widened flag set cannot reach C as a
    /// stale constant or a dropped argument.
    #[test]
    fn syscall_header_pins_every_filesystem_flag_word() {
        let h = body("tairix_syscall.h");
        assert!(
            h.contains(&format!(
                "#define TAIRIX_OPEN_FLAG_EXCLUSIVE {:#x}u",
                OpenFlags::EXCLUSIVE.bits()
            )),
            "fs_open flag bits: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_UNLINK_FLAG_DIRECTORY {:#x}u",
                UnlinkFlags::DIRECTORY.bits()
            )),
            "fs_unlink directory flag bit: {h}"
        );
        for (name, flag) in [
            ("EXPECT_NODE", UnlinkFlags::EXPECT_NODE),
            ("EXPECT_UNCHANGED", UnlinkFlags::EXPECT_UNCHANGED),
        ] {
            assert!(
                h.contains(&format!(
                    "#define TAIRIX_UNLINK_FLAG_{name} {:#x}u",
                    flag.bits()
                )),
                "fs_unlink {name} flag bit: {h}"
            );
        }
        assert!(
            h.contains(
                "int32_t tairix_sys_fs_unlink(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, void * a4);"
            ),
            "fs_unlink prototype carries the flags and expectation arguments: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_LINK_FLAG_FOLLOW {:#x}u",
                LinkFlags::FOLLOW.bits()
            )),
            "fs_link follow flag bit: {h}"
        );
        assert!(
            h.contains("int32_t tairix_sys_fs_link(void * a0, void * a1, uint32_t a2);"),
            "fs_link prototype carries both names and the flags argument: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RENAME_FLAG_NO_REPLACE {:#x}u",
                RenameFlags::NO_REPLACE.bits()
            )),
            "fs_rename no-replace flag bit: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RENAME_FLAG_EXPECT_NODE {:#x}u",
                RenameFlags::EXPECT_NODE.bits()
            )),
            "fs_rename expect-node flag bit: {h}"
        );
        assert!(
            h.contains(
                "int32_t tairix_sys_fs_rename(void * a0, void * a1, uint32_t a2, void * a3);"
            ),
            "fs_rename prototype carries the flags and expectation arguments: {h}"
        );
    }

    /// `fs_realpath()`'s mode and `fs_seek_region()`'s region kind are read from
    /// `lib/abi`, and their prototypes carry the word.
    #[test]
    fn syscall_header_pins_the_filesystem_value_words() {
        let h = body("tairix_syscall.h");
        for (name, mode) in [
            ("EXISTING", RealpathMode::Existing),
            ("FINAL", RealpathMode::Final),
            ("MISSING", RealpathMode::Missing),
        ] {
            assert!(
                h.contains(&format!(
                    "#define TAIRIX_REALPATH_MODE_{name} {}u",
                    mode.as_u32()
                )),
                "fs_realpath {name} mode: {h}"
            );
        }
        assert!(
            h.contains(
                "uint64_t tairix_sys_fs_realpath(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4, uint32_t a5);"
            ),
            "fs_realpath prototype carries the mode argument: {h}"
        );
        for (name, region) in [("DATA", SeekRegion::Data), ("HOLE", SeekRegion::Hole)] {
            assert!(
                h.contains(&format!(
                    "#define TAIRIX_SEEK_REGION_{name} {}u",
                    region.as_u32()
                )),
                "fs_seek_region {name} region: {h}"
            );
        }
        assert!(
            h.contains(
                "uint64_t tairix_sys_fs_seek_region(uint32_t a0, uint64_t a1, uint32_t a2);"
            ),
            "fs_seek_region prototype: {h}"
        );
        assert!(
            h.contains("int32_t tairix_sys_fs_punch(uint32_t a0, uint64_t a1, uint64_t a2);"),
            "fs_punch prototype: {h}"
        );
    }

    /// A create's mode and the umask word are read from `lib/abi`, and each
    /// call's prototype carries its `uint32_t` mode or mask.
    #[test]
    fn syscall_header_carries_the_create_mode_contract() {
        let h = body("tairix_syscall.h");
        for line in [
            format!("#define TAIRIX_FS_UMASK_BITS {FS_UMASK_BITS:#x}u"),
            format!("#define TAIRIX_FS_UMASK_QUERY {FS_UMASK_QUERY:#x}u"),
            String::from(
                "uint64_t tairix_sys_fs_open(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);",
            ),
            String::from(
                "int32_t tairix_sys_fs_mkdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);",
            ),
            String::from("uint64_t tairix_sys_fs_umask(uint32_t a0);"),
        ] {
            assert!(h.contains(&line), "{line} missing: {h}");
        }
    }

    /// The descriptor-relative contract is read from `lib/abi`, and each
    /// call's prototype carries its `dirfd` and flags slots, so a C caller
    /// can neither name a stale bit nor drop an argument.
    #[test]
    fn syscall_header_carries_the_descriptor_relative_contract() {
        use tairix_abi::{
            Access, AtFlags, NodeExpect, PathAt, FD_CWD, FS_OWNER_UNCHANGED, FS_PATH_MAX,
            FS_SYMLINK_MAX, STD_STREAM_COUNT,
        };
        let h = body("tairix_syscall.h");
        for line in [
            format!("#define TAIRIX_FS_PATH_MAX {FS_PATH_MAX}u"),
            format!("#define TAIRIX_FS_SYMLINK_MAX {FS_SYMLINK_MAX}u"),
            format!("#define TAIRIX_STD_STREAM_COUNT {STD_STREAM_COUNT}u"),
            format!("#define TAIRIX_FD_CWD {FD_CWD:#x}u"),
            format!(
                "#define TAIRIX_AT_FLAG_NO_FOLLOW {:#x}u",
                AtFlags::NO_FOLLOW.bits()
            ),
            format!(
                "#define TAIRIX_AT_FLAG_EMPTY_PATH {:#x}u",
                AtFlags::EMPTY_PATH.bits()
            ),
            format!("#define TAIRIX_ACCESS_READ {:#x}u", Access::READ.bits()),
            format!("#define TAIRIX_ACCESS_WRITE {:#x}u", Access::WRITE.bits()),
            format!("#define TAIRIX_ACCESS_EXEC {:#x}u", Access::EXEC.bits()),
            format!("#define TAIRIX_PATH_AT_LEN {}u", PathAt::WIRE_LEN),
            format!("#define TAIRIX_NODE_EXPECT_LEN {}u", NodeExpect::WIRE_LEN),
            format!("#define TAIRIX_FS_OWNER_UNCHANGED {FS_OWNER_UNCHANGED:#x}u"),
            String::from(
                "int32_t tairix_sys_fs_chdir(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3);",
            ),
            String::from(
                "int32_t tairix_sys_fs_access(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);",
            ),
            String::from(
                "int32_t tairix_sys_fs_set_owner(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4, uint32_t a5);",
            ),
            String::from(
                "int32_t tairix_sys_fs_symlink(void * a0, uintptr_t a1, uint32_t a2, void * a3, uintptr_t a4);",
            ),
            String::from(
                "uint64_t tairix_sys_fs_readlink(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);",
            ),
            String::from(
                "uint64_t tairix_sys_fs_attr_get(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);",
            ),
            String::from(
                "int32_t tairix_sys_fs_attr_set(uint32_t a0, void * a1, uintptr_t a2, void * a3, uintptr_t a4);",
            ),
            String::from(
                "uint64_t tairix_sys_fs_attr_list(uint32_t a0, uint64_t a1, void * a2, uintptr_t a3);",
            ),
            String::from(
                "int32_t tairix_sys_fs_attr_remove(uint32_t a0, void * a1, uintptr_t a2);",
            ),
        ] {
            assert!(h.contains(&line), "{line} missing: {h}");
        }
    }

    /// A pointer a call may omit is still a pointer to C, so the prototype is
    /// the one the stub implementing it has on every target, 32-bit included.
    #[test]
    fn a_pointer_a_call_may_omit_is_a_pointer_in_c() {
        let h = body("tairix_syscall.h");
        assert!(
            h.contains(
                "uint64_t tairix_sys_spawn(void * a0, uintptr_t a1, void * a2, uintptr_t a3, void * a4, uintptr_t a5);"
            ),
            "spawn's optional blocks are pointers: {h}"
        );
    }

    /// The `fs_set_times()` record is its wire encoding exactly, every field
    /// where `lib/abi`'s encoder writes it.
    #[test]
    fn the_times_record_lays_out_as_its_wire_encoding() {
        use tairix_abi::{StampChange, TimesChange};
        fn at(wire: &[u8], field: &[u8]) -> usize {
            wire.windows(field.len())
                .position(|window| window == field)
                .expect("each field's bytes are distinct")
        }
        let h = body("tairix_syscall.h");
        let accessed = Time64::new(0x1817_1615_1413_1211, 0x0323_2221).expect("canonical");
        let modified = Time64::new(0x2827_2625_2423_2221 + 0x10, 0x0333_3231).expect("canonical");
        let change = TimesChange {
            accessed: StampChange::At(accessed),
            modified: StampChange::At(modified),
            nearest: true,
        };
        let wire = change.to_le_bytes();
        let offsets = c_field_offsets(&h, "tairix_times_change");
        assert_eq!(
            offsets.len(),
            7,
            "every field but the reserved word: {offsets:?}"
        );
        assert_eq!(
            offsets[..4],
            named(&[
                ("accessed_secs", at(&wire, &accessed.secs().to_le_bytes())),
                ("modified_secs", at(&wire, &modified.secs().to_le_bytes())),
                (
                    "accessed_nanos",
                    at(&wire, &accessed.subsec_nanos().to_le_bytes())
                ),
                (
                    "modified_nanos",
                    at(&wire, &modified.subsec_nanos().to_le_bytes())
                ),
            ])[..]
        );
        assert_eq!(
            offsets[4..],
            named(&[("accessed_how", 24), ("modified_how", 28), ("flags", 32)])[..]
        );
        assert_eq!(
            u32::from_le_bytes(wire[24..28].try_into().unwrap()),
            StampChange::AT_WORD
        );
        assert_eq!(
            u32::from_le_bytes(wire[32..36].try_into().unwrap()),
            TimesChange::NEAREST
        );
        assert!(h.contains(&format!(
            "#define TAIRIX_TIMES_CHANGE_LEN {}u",
            TimesChange::WIRE_LEN
        )));
    }

    /// Each C record a path call reads is its wire encoding exactly: every
    /// field where `lib/abi`'s encoder writes it, so a C caller fills the
    /// struct and passes its address.
    #[test]
    fn path_call_records_lay_out_as_their_wire_encoding() {
        use tairix_abi::{NodeExpect, PathAt};
        fn at(wire: &[u8], field: &[u8]) -> usize {
            wire.windows(field.len())
                .position(|window| window == field)
                .expect("each field's bytes are distinct")
        }
        let h = body("tairix_syscall.h");

        let path_at = PathAt {
            dirfd: 0x0403_0201,
            len: 0x0807_0605,
            path: 0x100f_0e0d_0c0b_0a09,
        };
        let wire = path_at.to_le_bytes();
        assert_eq!(
            c_field_offsets(&h, "tairix_path_at"),
            named(&[
                ("dirfd", at(&wire, &path_at.dirfd.to_le_bytes())),
                ("len", at(&wire, &path_at.len.to_le_bytes())),
                ("path", at(&wire, &path_at.path.to_le_bytes())),
            ])
        );

        let expect = NodeExpect {
            id: tairix_abi::FileId {
                volume: [
                    0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
                    0x0e, 0x0f, 0x10,
                ],
                node: 0x1817_1615_1413_1211,
            },
            content_gen: 0x2827_2625_2423_2221,
            size: 0x3837_3635_3433_3231,
            modified: Time64::new(0x4847_4645_4443_4241, 0x0353_5251).expect("canonical"),
            changed: Time64::new(0x6867_6665_6463_6261, 0x0373_7271).expect("canonical"),
        };
        let wire = expect.to_le_bytes();
        assert_eq!(
            c_field_offsets(&h, "tairix_node_expect"),
            named(&[
                ("volume", at(&wire, &expect.id.volume)),
                ("node", at(&wire, &expect.id.node.to_le_bytes())),
                ("content_gen", at(&wire, &expect.content_gen.to_le_bytes())),
                ("size", at(&wire, &expect.size.to_le_bytes())),
                (
                    "modified_secs",
                    at(&wire, &expect.modified.secs().to_le_bytes()),
                ),
                (
                    "changed_secs",
                    at(&wire, &expect.changed.secs().to_le_bytes()),
                ),
                (
                    "modified_nanos",
                    at(&wire, &expect.modified.subsec_nanos().to_le_bytes()),
                ),
                (
                    "changed_nanos",
                    at(&wire, &expect.changed.subsec_nanos().to_le_bytes()),
                ),
            ])
        );
    }

    #[test]
    fn syscall_header_has_numbers_and_prototypes() {
        let h = body("tairix_syscall.h");
        assert!(h.contains("#ifndef TAIRIX_SYSCALL_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(h.contains("extern \"C\""), "C++ guard present");
        assert!(h.contains("#define TAIRIX_SYS_EXIT 1u"), "syscall number");
        assert!(
            h.contains("void tairix_sys_yield(void);"),
            "nullary prototype: {h}"
        );
        assert!(
            h.contains("int32_t tairix_sys_ipc_send(uint64_t a0, void * a1, uintptr_t a2);"),
            "typed prototype: {h}"
        );
        // The wait() poll flag bit is read from lib/abi, never re-typed, and
        // the prototype carries its uint32_t flags argument.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_WAIT_FLAG_NONBLOCK {:#x}u",
                WaitFlags::NONBLOCK.bits()
            )),
            "wait nonblock flag bit: {h}"
        );
        assert!(
            h.contains("uint64_t tairix_sys_wait(int64_t a0, void * a1, uint32_t a2);"),
            "wait prototype carries the flags argument: {h}"
        );
        // The fs_set_mode() permission mask is read from lib/abi, never
        // re-typed, and the prototype carries its uint32_t mode argument.
        assert!(
            h.contains(&format!("#define TAIRIX_FS_MODE_MASK {FS_MODE_MASK:#x}u")),
            "fs_set_mode permission mask: {h}"
        );
        assert!(
            h.contains(
                "int32_t tairix_sys_fs_set_mode(uint32_t a0, void * a1, uintptr_t a2, uint32_t a3, uint32_t a4);"
            ),
            "fs_set_mode prototype carries the mode and flags arguments: {h}"
        );
        // The signal() control-signal discriminants are read from lib/abi,
        // never re-typed, and the prototype carries its (pid, signal) args.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SIGNAL_TERMINATE {}u",
                Signal::Terminate.as_u32()
            )),
            "signal terminate discriminant: {h}"
        );
        assert!(
            h.contains("int32_t tairix_sys_signal(int64_t a0, uint32_t a1);"),
            "signal prototype carries the pid and signal arguments: {h}"
        );
        // The stop-report flag, the two line-discipline signals, and the
        // typed wait-status record are read from lib/abi, never re-typed.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_WAIT_FLAG_STOPPED {:#x}u",
                WaitFlags::STOPPED.bits()
            )),
            "wait stopped flag bit: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SIGNAL_STOP {}u",
                Signal::Stop.as_u32()
            )),
            "signal stop discriminant: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SIGNAL_INTERRUPT {}u",
                Signal::Interrupt.as_u32()
            )),
            "signal interrupt discriminant: {h}"
        );
        assert!(
            h.contains("} tairix_wait_status_t;"),
            "wait status record struct: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_WAIT_STATUS_KIND_STOPPED {}u",
                tairix_abi::WAIT_STATUS_KIND_STOPPED
            )),
            "wait status stopped kind: {h}"
        );
        assert!(
            h.contains("int32_t tairix_sys_console_foreground(uint32_t a0, int64_t a1);"),
            "console_foreground prototype carries the fd and pid arguments: {h}"
        );
    }

    /// The `sched_set_priority()` contract: the prototype carries its
    /// `(pid, level)` arguments and the service-level discriminants are
    /// read from `lib/abi`, never re-typed.
    #[test]
    fn syscall_header_carries_the_sched_priority_contract() {
        let h = body("tairix_syscall.h");
        assert!(
            h.contains("int32_t tairix_sys_sched_set_priority(int64_t a0, uint32_t a1);"),
            "sched_set_priority prototype carries the pid and level arguments: {h}"
        );
        for (name, level) in [
            ("TAIRIX_SCHED_PRIORITY_HIGH", SchedPriority::High),
            ("TAIRIX_SCHED_PRIORITY_NORMAL", SchedPriority::Normal),
            ("TAIRIX_SCHED_PRIORITY_LOW", SchedPriority::Low),
        ] {
            let line = format!("#define {name} {}u", level.as_u32());
            assert!(h.contains(&line), "level constant pinned: {line}");
        }
        // The record mirror carries the same level, so a C consumer can
        // interpret tairix_process_record.priority with one vocabulary.
        let s = body("tairix_sysinfo.h");
        assert!(
            s.contains("uint32_t priority;"),
            "process record mirror carries the service level: {s}"
        );
    }

    /// The `system_power()` contract: the prototype carries its `action`
    /// argument and the transition discriminants are read from `lib/abi`,
    /// never re-typed.
    #[test]
    fn syscall_header_carries_the_system_power_contract() {
        let h = body("tairix_syscall.h");
        assert!(
            h.contains("int32_t tairix_sys_system_power(uint32_t a0);"),
            "system_power prototype carries the action argument: {h}"
        );
        for (name, action) in [
            ("TAIRIX_POWER_ACTION_POWER_OFF", PowerAction::PowerOff),
            ("TAIRIX_POWER_ACTION_RESTART", PowerAction::Restart),
        ] {
            let line = format!("#define {name} {}u", action.as_u32());
            assert!(h.contains(&line), "action constant pinned: {line}");
        }
    }

    /// The reserved load-failure and fault exit statuses are read from
    /// `lib/abi` and emitted into the wait contract, never re-typed, so the C
    /// view can never drift from the source of truth.
    #[test]
    fn syscall_header_carries_the_reserved_exit_statuses() {
        let h = body("tairix_syscall.h");
        for (name, value) in [
            ("TAIRIX_LOAD_NOT_FOUND", tairix_abi::LOAD_NOT_FOUND),
            ("TAIRIX_LOAD_UNVERIFIED", tairix_abi::LOAD_UNVERIFIED),
            ("TAIRIX_LOAD_MALFORMED", tairix_abi::LOAD_MALFORMED),
            ("TAIRIX_LOAD_OOM", tairix_abi::LOAD_OOM),
            ("TAIRIX_FAULT_EXIT_STATUS", tairix_abi::FAULT_EXIT_STATUS),
            ("TAIRIX_OOM_EXIT_STATUS", tairix_abi::OOM_EXIT_STATUS),
            (
                "TAIRIX_MEMORY_BOUND_EXIT_STATUS",
                tairix_abi::MEMORY_BOUND_EXIT_STATUS,
            ),
        ] {
            assert!(
                h.contains(&format!("#define {name} ((int32_t){value})")),
                "load status {name}: {h}"
            );
        }
    }

    #[test]
    fn rlimit_header_pins_kinds_and_struct() {
        let h = body("tairix_rlimit.h");
        assert!(h.contains("#ifndef TAIRIX_RLIMIT_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // The no-limit sentinel and a representative kind are read from
        // lib/abi, never re-typed.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RLIMIT_INFINITY ((uint64_t){RLIMIT_INFINITY}u)"
            )),
            "infinity sentinel: {h}"
        );
        assert!(
            h.contains("#define TAIRIX_LIMIT_KIND_PROCESSES ((uint32_t)2u)"),
            "processes kind macro: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_LIMIT_KIND_COUNT ((uint32_t){}u)",
                LimitKind::COUNT
            )),
            "kind count: {h}"
        );
        assert!(
            h.contains("typedef struct tairix_resource_limit {"),
            "resource-limit struct: {h}"
        );
        assert_eq!(
            core::mem::size_of::<ResourceLimit>(),
            16,
            "ResourceLimit repr(C) size"
        );
    }

    #[test]
    fn time_header_pins_layout_and_values() {
        let h = body("tairix_time.h");
        assert!(h.contains("#ifndef TAIRIX_TIME_H"), "guard present");
        assert!(h.contains("typedef struct tairix_time64 {"), "time struct");
        assert!(
            h.contains("typedef struct tairix_duration64 {"),
            "duration struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(h.contains(&format!("#define TAIRIX_NANOS_PER_SEC {NANOS_PER_SEC}u")));
        assert!(h.contains(&format!(
            "#define TAIRIX_TIME64_WIRE_LEN {}u",
            Time64::WIRE_LEN
        )));
        assert!(h.contains(&format!(
            "#define TAIRIX_RELEASE_EPOCH_SECS INT64_C({RELEASE_EPOCH_SECS})"
        )));
        assert!(h.contains(&format!(
            "#define TAIRIX_PLAUSIBLE_FUTURE_SECS INT64_C({PLAUSIBLE_FUTURE_SECS})"
        )));
        // The C struct mirrors the #[repr(C)] Rust layout (8 + 4 + 4 pad).
        assert_eq!(core::mem::size_of::<Time64>(), 16, "Time64 repr(C) size");
        assert_eq!(core::mem::align_of::<Time64>(), 8, "Time64 repr(C) align");
        assert_eq!(core::mem::size_of::<Duration64>(), 16, "Duration64 size");
    }

    #[test]
    fn random_header_pins_flags_and_limits() {
        let h = body("tairix_random.h");
        assert!(h.contains("#ifndef TAIRIX_RANDOM_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RANDOM_FLAG_NON_BLOCKING {:#x}u",
                RandomFlags::NON_BLOCKING.bits()
            )),
            "non-blocking flag bit: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RANDOM_RESERVE_DEFAULT_BYTES ((uintptr_t){RANDOM_RESERVE_DEFAULT_BYTES}u)"
            )),
            "reserve default: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_RANDOM_REQUEST_MAX_BYTES ((uintptr_t){RANDOM_REQUEST_MAX_BYTES}u)"
            )),
            "request max: {h}"
        );
    }

    #[test]
    fn memory_header_pins_map_flags() {
        let h = body("tairix_memory.h");
        assert!(h.contains("#ifndef TAIRIX_MEMORY_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // The granule is read from lib/abi, never re-typed.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_PAGE_SIZE ((uintptr_t){PAGE_SIZE}u)"
            )),
            "page granule: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MAP_FLOOR ((uintptr_t){MAP_FLOOR:#x}u)"
            )),
            "mapping floor: {h}"
        );
        // The flag bit value is read from lib/abi, never re-typed.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MAP_FLAG_FIXED {:#x}u",
                MapFlags::FIXED.bits()
            )),
            "fixed flag bit: {h}"
        );
    }

    #[test]
    fn hwtree_header_pins_enums_and_layout() {
        let h = body("tairix_hwtree.h");
        assert!(h.contains("#ifndef TAIRIX_HWTREE_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(h.contains(&format!(
            "#define TAIRIX_HWTREE_VERSION {HWTREE_VERSION_V1}u"
        )));
        assert!(h.contains(&format!("#define TAIRIX_HW_NODE_ROOT {HW_NODE_ROOT}u")));
        assert!(
            h.contains(&format!(
                "#define TAIRIX_HW_NODE_WIRE_LEN {}u",
                HwNode::WIRE_LEN
            )),
            "node wire len: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_HW_CLASS_NETWORK ((uint16_t){}u)",
                HwDeviceClass::Network.as_u16()
            )),
            "device class macro: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_HW_MATCH_PCI ((uint16_t){}u)",
                HwMatchKind::Pci.as_u16()
            )),
            "match kind macro: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_HW_RES_IRQ ((uint16_t){}u)",
                HwResourceKind::Irq.as_u16()
            )),
            "resource kind macro: {h}"
        );
        for (name, flag) in [
            ("DMA_TRANSLATED", HwResource::DMA_TRANSLATED),
            ("DMA_SNOOPED", HwResource::DMA_SNOOPED),
            ("IRQ_MESSAGE", tairix_abi::hwtree::IRQ_MESSAGE),
            ("IRQ_EDGE", tairix_abi::hwtree::IRQ_EDGE),
        ] {
            assert!(
                h.contains(&format!("#define TAIRIX_HW_RES_FLAG_{name} {flag}u")),
                "{name}: {h}"
            );
        }
        assert!(h.contains("typedef struct tairix_hw_node {"), "node struct");
        for ending in tairix_abi::driver::DriverEnding::ALL {
            assert!(
                h.contains(&format!(
                    "#define TAIRIX_HW_ENDING_{} ((uint8_t){}u)",
                    ending.name().to_ascii_uppercase(),
                    ending.as_u8()
                )),
                "{ending:?}: {h}"
            );
        }
        // Every byte of the node's header is a field of the C struct.
        let node = h
            .split("typedef struct tairix_hw_node {")
            .nth(1)
            .and_then(|rest| rest.split("tairix_hw_match_key_t").next())
            .expect("the node struct names its header fields first");
        let header: usize = node
            .lines()
            .filter_map(|line| {
                let ty = line.split_whitespace().next()?;
                match ty {
                    "uint32_t" => Some(4),
                    "uint16_t" => Some(2),
                    "uint8_t" => Some(1),
                    _ => None,
                }
            })
            .sum();
        assert_eq!(header, HW_NODE_HEADER_LEN, "node header fields: {node}");
        // The flat record structs mirror their #[repr(C)] layout exactly,
        // so their wire size equals their in-memory size.
        assert_eq!(core::mem::size_of::<HwMatchKey>(), HwMatchKey::WIRE_LEN);
        assert_eq!(core::mem::size_of::<HwResource>(), HwResource::WIRE_LEN);
    }

    #[test]
    fn ipc_header_pins_layout_and_values() {
        use tairix_abi::ipc::IPC_MESSAGE_MAX_PAYLOAD_LEN;
        let h = body("tairix_ipc.h");
        assert!(h.contains("#ifndef TAIRIX_IPC_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("typedef struct tairix_ipc_message_header {"),
            "message-header struct"
        );
        assert!(
            h.contains("typedef struct tairix_port_name {"),
            "port-name struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_IPC_MESSAGE_HEADER_MAGIC {IPC_MESSAGE_HEADER_MAGIC:#x}u"
            )),
            "magic word: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_IPC_MESSAGE_MAX_PAYLOAD_LEN {IPC_MESSAGE_MAX_PAYLOAD_LEN}u"
            )),
            "max payload: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_IPC_MESSAGE_HEADER_WIRE_LEN {}u",
                IpcMessageHeader::WIRE_LEN
            )),
            "header wire len: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_PORT_NAME_MAX_LEN {PORT_NAME_MAX_LEN}u"
            )),
            "port-name max len: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_PORT_NAME_WIRE_LEN {}u",
                PortName::WIRE_LEN
            )),
            "port-name wire len: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_CALL_RECV_FLAG_NON_BLOCKING {:#x}u",
                CallRecvFlags::NON_BLOCKING.bits()
            )),
            "call_recv non-blocking flag bit: {h}"
        );
        // The C structs mirror the #[repr(C)] Rust layout.
        assert_eq!(
            core::mem::size_of::<IpcMessageHeader>(),
            32,
            "IpcMessageHeader repr(C) size"
        );
        assert_eq!(
            core::mem::align_of::<IpcMessageHeader>(),
            8,
            "IpcMessageHeader repr(C) align"
        );
        assert_eq!(
            core::mem::size_of::<PortName>(),
            32,
            "PortName repr(C) size"
        );
        assert_eq!(
            core::mem::align_of::<PortName>(),
            1,
            "PortName repr(C) align"
        );
    }

    #[test]
    fn stdinfo_header_pins_fd_versions_and_discriminants() {
        let h = body("tairix_stdinfo.h");
        assert!(h.contains("#ifndef TAIRIX_STDINFO_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(
            h.contains(&format!("#define TAIRIX_STDINFO_FD {STDINFO_FD}u")),
            "reserved fd: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_VERSION_V1 {STDINFO_VERSION_V1}u"
            )),
            "version v1: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_VERSION_CURRENT {STDINFO_VERSION_CURRENT}u"
            )),
            "current version: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_KIND_OMISSION ((uint8_t){}u)",
                StdInfoKind::Omission as u8
            )),
            "omission discriminant: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_KIND_CONTEXT ((uint8_t){}u)",
                StdInfoKind::Context as u8
            )),
            "context discriminant: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_SEVERITY_INFO ((uint8_t){}u)",
                Severity::Info as u8
            )),
            "info severity: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_STDINFO_SEVERITY_DEBUG ((uint8_t){}u)",
                Severity::Debug as u8
            )),
            "debug severity: {h}"
        );
    }

    #[test]
    fn manifest_header_pins_layout_and_values() {
        let h = body("tairix_manifest.h");
        assert!(h.contains("#ifndef TAIRIX_MANIFEST_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("typedef struct tairix_manifest_header {"),
            "manifest-header struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MANIFEST_MAGIC {MANIFEST_MAGIC:#x}u"
            )),
            "magic word: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MANIFEST_MAX_CAPABILITIES {MANIFEST_MAX_CAPABILITIES}u"
            )),
            "max capabilities: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SYSCALL_TABLE_HASH_LEN {SYSCALL_TABLE_HASH_LEN}u"
            )),
            "hash length: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MANIFEST_HEADER_WIRE_LEN {}u",
                ManifestHeader::WIRE_LEN
            )),
            "header wire len: {h}"
        );
        // The C struct mirrors the #[repr(C)] Rust layout (no trailing pad).
        assert_eq!(
            core::mem::size_of::<ManifestHeader>(),
            ManifestHeader::WIRE_LEN,
            "ManifestHeader repr(C) size equals wire len"
        );
        assert_eq!(
            core::mem::align_of::<ManifestHeader>(),
            4,
            "ManifestHeader repr(C) align"
        );
    }

    #[test]
    fn input_header_pins_the_device_time_and_the_timed_record() {
        let h = body("tairix_input.h");
        for want in [
            format!(
                "#define TAIRIX_POINTER_EDGE_UNTIMED ((uint64_t){}u)",
                tairix_abi::POINTER_EDGE_UNTIMED
            ),
            format!(
                "#define TAIRIX_TIMED_POINTER_WIRE_LEN {}u",
                tairix_abi::TimedPointer::WIRE_LEN
            ),
        ] {
            assert!(h.contains(&want), "missing {want}");
        }
    }

    #[test]
    fn input_header_pins_constants_and_discriminants() {
        use tairix_abi::{
            KeyEdge, KeyInput, NamedKeyCode, PointerButtonCode, PointerInput, BUTTON_NONE,
            KEY_CLASS_CHAR, KEY_CLASS_NAMED, KEY_CLASS_NONE, KEY_EDGE_MAGIC, KEY_INPUT_MAGIC,
            MOD_ALT, MOD_CTRL, MOD_MASK, MOD_META, MOD_SHIFT, POINTER_INPUT_MAGIC,
        };
        let h = body("tairix_input.h");
        assert!(h.contains("#ifndef TAIRIX_INPUT_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");

        // Values are read from lib/abi, never re-typed: assert they match.
        let mut expected = vec![
            format!("#define TAIRIX_POINTER_INPUT_MAGIC {POINTER_INPUT_MAGIC:#x}u"),
            format!("#define TAIRIX_KEY_EDGE_MAGIC {KEY_EDGE_MAGIC:#x}u"),
            format!("#define TAIRIX_KEY_INPUT_MAGIC {KEY_INPUT_MAGIC:#x}u"),
            format!(
                "#define TAIRIX_POINTER_INPUT_WIRE_LEN {}u",
                PointerInput::WIRE_LEN
            ),
            format!("#define TAIRIX_KEY_EDGE_WIRE_LEN {}u", KeyEdge::WIRE_LEN),
            format!("#define TAIRIX_KEY_INPUT_WIRE_LEN {}u", KeyInput::WIRE_LEN),
            format!(
                "#define TAIRIX_SCROLL_UNITS_PER_DETENT ((int32_t){})",
                tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT
            ),
        ];
        for (name, value) in INPUT_KINDS.into_iter().chain([
            ("TAIRIX_INPUT_BUTTON_NONE", BUTTON_NONE),
            (
                "TAIRIX_POINTER_BUTTON_PRIMARY",
                PointerButtonCode::Primary.code(),
            ),
            (
                "TAIRIX_POINTER_BUTTON_SECONDARY",
                PointerButtonCode::Secondary.code(),
            ),
            (
                "TAIRIX_POINTER_BUTTON_MIDDLE",
                PointerButtonCode::Middle.code(),
            ),
            ("TAIRIX_KEY_CLASS_NONE", KEY_CLASS_NONE),
            ("TAIRIX_KEY_CLASS_CHAR", KEY_CLASS_CHAR),
            ("TAIRIX_KEY_CLASS_NAMED", KEY_CLASS_NAMED),
        ]) {
            expected.push(format!("#define {name} ((uint16_t){value}u)"));
        }
        for (name, bits) in [
            ("TAIRIX_MOD_SHIFT", MOD_SHIFT),
            ("TAIRIX_MOD_CTRL", MOD_CTRL),
            ("TAIRIX_MOD_ALT", MOD_ALT),
            ("TAIRIX_MOD_META", MOD_META),
            ("TAIRIX_MOD_MASK", MOD_MASK),
        ] {
            expected.push(format!("#define {name} ((uint16_t){bits:#x}u)"));
        }
        for (name, code) in NAMED_KEY_CODES {
            expected.push(format!("#define {name} ((uint16_t){code}u)"));
        }
        for (name, usage) in PHYSICAL_KEYS {
            expected.push(format!("#define {name} ((uint16_t){usage:#x}u)"));
        }
        {
            use tairix_abi::touch::{
                TouchButtons, TouchFrame, TouchSurface, CONTACT_PALM, CONTACT_TOUCHING,
                TOUCH_CONTACTS_MAX, TOUCH_FRAME_MAGIC,
            };
            expected.push(format!(
                "#define TAIRIX_TOUCH_FRAME_MAGIC {TOUCH_FRAME_MAGIC:#x}u"
            ));
            expected.push(format!(
                "#define TAIRIX_TOUCH_FRAME_WIRE_LEN {}u",
                TouchFrame::WIRE_LEN
            ));
            expected.push(format!(
                "#define TAIRIX_TOUCH_CONTACTS_MAX {TOUCH_CONTACTS_MAX}u"
            ));
            for (name, value) in [
                (
                    "TAIRIX_TOUCH_SURFACE_TOUCHPAD",
                    TouchSurface::Touchpad.code(),
                ),
                (
                    "TAIRIX_TOUCH_SURFACE_CLICKPAD",
                    TouchSurface::Clickpad.code(),
                ),
                ("TAIRIX_TOUCH_SURFACE_SCREEN", TouchSurface::Screen.code()),
                ("TAIRIX_TOUCH_BUTTON_PRIMARY", TouchButtons::PRIMARY),
                ("TAIRIX_TOUCH_BUTTON_SECONDARY", TouchButtons::SECONDARY),
                ("TAIRIX_TOUCH_BUTTON_MIDDLE", TouchButtons::MIDDLE),
                ("TAIRIX_TOUCH_CONTACT_TOUCHING", CONTACT_TOUCHING),
                ("TAIRIX_TOUCH_CONTACT_PALM", CONTACT_PALM),
            ] {
                expected.push(format!("#define {name} ((uint8_t){value}u)"));
            }
        }
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // The named-key discriminants are frozen at their lib/abi values.
        assert_eq!(NamedKeyCode::Enter.code(), 1, "Enter wire code frozen");
        assert_eq!(NamedKeyCode::F12.code(), 26, "F12 wire code frozen");
    }

    /// The C mirror covers the whole manifest header and nothing more. A
    /// field added to `AppInfoHeader` without a row in
    /// [`APPINFO_HEADER_FIELDS`] leaves the widths short and fails here,
    /// instead of shipping a C struct of the same name and a different shape.
    #[test]
    fn the_c_appinfo_mirror_covers_every_wire_byte() {
        use tairix_abi::AppInfoHeader;
        let total: usize = APPINFO_HEADER_FIELDS.iter().map(|&(_, width)| width).sum();
        assert_eq!(
            total,
            AppInfoHeader::WIRE_LEN,
            "C mirror field widths must sum to the manifest wire length"
        );
        let h = body("tairix_appinfo.h");
        for &(declaration, _) in APPINFO_HEADER_FIELDS {
            assert!(
                h.contains(&format!("    {declaration};")),
                "missing `{declaration}` in:\n{h}"
            );
        }
    }

    #[test]
    fn appinfo_header_pins_layout_constants_and_names() {
        use tairix_abi::{
            AppInfoHeader, BundleEntry, LibraryCategory, LibraryScope, APPINFO_MAGIC,
            APPINFO_MAX_BROWSE, APPINFO_MAX_CAPABILITIES, APPINFO_MAX_MIME, APPINFO_MAX_PUBLISH,
            BUNDLE_ID_MAX, BUNDLE_NAME_MAX, BUNDLE_TITLE_MAX, BUNDLE_VERSION_MAX,
            DOCUMENTS_FOLDER_MAX, LIBRARY_ICON_MAX, MIME_ENTRY_LEN, MIME_TYPE_MAX,
            SERVICE_TYPE_ENTRY_LEN, SYSTEM_LIBRARIES_DIR,
        };
        let h = body("tairix_appinfo.h");
        assert!(h.contains("#ifndef TAIRIX_APPINFO_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("typedef struct tairix_appinfo_header {"),
            "appinfo-header struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        let expected = [
            format!("#define TAIRIX_APPINFO_MAGIC {APPINFO_MAGIC:#x}u"),
            format!("#define TAIRIX_APPINFO_MAX_CAPABILITIES {APPINFO_MAX_CAPABILITIES}u"),
            format!("#define TAIRIX_APPINFO_MAX_MIME {APPINFO_MAX_MIME}u"),
            format!("#define TAIRIX_BUNDLE_ID_MAX {BUNDLE_ID_MAX}u"),
            format!("#define TAIRIX_BUNDLE_NAME_MAX {BUNDLE_NAME_MAX}u"),
            format!("#define TAIRIX_BUNDLE_TITLE_MAX {BUNDLE_TITLE_MAX}u"),
            format!("#define TAIRIX_BUNDLE_VERSION_MAX {BUNDLE_VERSION_MAX}u"),
            format!("#define TAIRIX_MIME_TYPE_MAX {MIME_TYPE_MAX}u"),
            format!("#define TAIRIX_MIME_ENTRY_LEN {MIME_ENTRY_LEN}u"),
            format!("#define TAIRIX_APPINFO_MAX_BROWSE {APPINFO_MAX_BROWSE}u"),
            format!("#define TAIRIX_APPINFO_MAX_PUBLISH {APPINFO_MAX_PUBLISH}u"),
            format!("#define TAIRIX_SERVICE_TYPE_ENTRY_LEN {SERVICE_TYPE_ENTRY_LEN}u"),
            format!("#define TAIRIX_LIBRARY_ICON_MAX {LIBRARY_ICON_MAX}u"),
            format!("#define TAIRIX_DOCUMENTS_FOLDER_MAX {DOCUMENTS_FOLDER_MAX}u"),
            format!(
                "#define TAIRIX_APPINFO_HEADER_WIRE_LEN {}u",
                AppInfoHeader::WIRE_LEN
            ),
            format!("#define TAIRIX_SYSTEM_LIBRARIES_DIR \"{SYSTEM_LIBRARIES_DIR}\""),
            format!(
                "#define TAIRIX_LIBRARY_SCOPE_BUNDLE ((uint8_t){}u)",
                LibraryScope::Bundle as u8
            ),
            format!(
                "#define TAIRIX_LIBRARY_SCOPE_SYSTEM ((uint8_t){}u)",
                LibraryScope::System as u8
            ),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // Every permitted bundle entry name is exported, read from lib/abi.
        for entry in BundleEntry::ALL {
            let line = format!(
                "#define TAIRIX_BUNDLE_ENTRY_{} \"{}\"",
                entry.as_str().to_ascii_uppercase(),
                entry.as_str()
            );
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
        // Every program-library folder wire byte is exported, read from
        // lib/abi, alongside the "not listed" zero and the struct fields
        // that carry the listing.
        assert!(
            h.contains("#define TAIRIX_APPINFO_LIBRARY_NONE ((uint8_t)0u)"),
            "missing the not-listed wire byte in:\n{h}"
        );
        for category in LibraryCategory::ALL {
            let line = format!(
                "#define TAIRIX_APPINFO_LIBRARY_{} ((uint8_t){}u)",
                category.as_str().to_ascii_uppercase(),
                LibraryCategory::to_wire(Some(category))
            );
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
        assert!(
            h.contains("uint8_t library_icon[TAIRIX_LIBRARY_ICON_MAX];"),
            "missing the library-icon field in:\n{h}"
        );
        // The listing wire encoding is frozen at its lib/abi values.
        assert_eq!(
            LibraryCategory::to_wire(Some(LibraryCategory::Accessories)),
            1,
            "Accessories wire byte frozen"
        );
        assert_eq!(
            LibraryCategory::to_wire(Some(LibraryCategory::Other)),
            10,
            "Other wire byte frozen"
        );
        // The C struct mirrors the #[repr(C)] Rust layout (no trailing pad).
        assert_eq!(
            core::mem::size_of::<AppInfoHeader>(),
            AppInfoHeader::WIRE_LEN,
            "AppInfoHeader repr(C) size equals wire len"
        );
        assert_eq!(
            core::mem::align_of::<AppInfoHeader>(),
            4,
            "AppInfoHeader repr(C) align"
        );
        // The library-scope discriminants are frozen at their lib/abi values.
        assert_eq!(LibraryScope::Bundle as u8, 0, "Bundle scope discriminant");
        assert_eq!(LibraryScope::System as u8, 1, "System scope discriminant");
    }

    #[test]
    fn rxe_header_pins_layout_constants_and_discriminants() {
        use tairix_abi::{
            LoadHeader, RxePermission, Segment, LOAD_FLAG_PIE, LOAD_MAGIC, LOAD_MAX_SEGMENTS,
            RXE_PAGE_SIZE, SEG_FLAG_EXEC, SEG_FLAG_READ, SEG_FLAG_WRITE, SYSCALL_TABLE_HASH_LEN,
        };
        let h = body("tairix_rxe.h");
        assert!(h.contains("#ifndef TAIRIX_RXE_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("typedef struct tairix_load_header {"),
            "load-header struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        let expected = [
            format!("#define TAIRIX_LOAD_MAGIC {LOAD_MAGIC:#x}u"),
            format!("#define TAIRIX_RXE_PAGE_SIZE ((uint64_t){RXE_PAGE_SIZE}ull)"),
            format!("#define TAIRIX_LOAD_MAX_SEGMENTS ((uintptr_t){LOAD_MAX_SEGMENTS}u)"),
            format!("#define TAIRIX_LOAD_FLAG_PIE {LOAD_FLAG_PIE:#x}u"),
            format!("#define TAIRIX_SEG_FLAG_READ {SEG_FLAG_READ:#x}u"),
            format!("#define TAIRIX_SEG_FLAG_WRITE {SEG_FLAG_WRITE:#x}u"),
            format!("#define TAIRIX_SEG_FLAG_EXEC {SEG_FLAG_EXEC:#x}u"),
            format!(
                "#define TAIRIX_LOAD_HEADER_WIRE_LEN {}u",
                LoadHeader::WIRE_LEN
            ),
            format!("#define TAIRIX_SEGMENT_WIRE_LEN {}u", Segment::WIRE_LEN),
            format!(
                "#define TAIRIX_RXE_PERMISSION_READ_ONLY ((uint8_t){}u)",
                RxePermission::ReadOnly as u8
            ),
            format!(
                "#define TAIRIX_RXE_PERMISSION_READ_EXECUTE ((uint8_t){}u)",
                RxePermission::ReadExecute as u8
            ),
            format!(
                "#define TAIRIX_RXE_PERMISSION_READ_WRITE ((uint8_t){}u)",
                RxePermission::ReadWrite as u8
            ),
            format!("uint8_t cfi_tag[{SYSCALL_TABLE_HASH_LEN}];"),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // The C struct mirrors the #[repr(C)] Rust layout (no trailing pad).
        assert_eq!(
            core::mem::size_of::<LoadHeader>(),
            LoadHeader::WIRE_LEN,
            "LoadHeader repr(C) size equals wire len"
        );
        assert_eq!(
            core::mem::align_of::<LoadHeader>(),
            8,
            "LoadHeader repr(C) align"
        );
        // The permission discriminants are frozen at their lib/abi values.
        assert_eq!(RxePermission::ReadOnly as u8, 0, "ReadOnly discriminant");
        assert_eq!(
            RxePermission::ReadExecute as u8,
            1,
            "ReadExecute discriminant"
        );
        assert_eq!(RxePermission::ReadWrite as u8, 2, "ReadWrite discriminant");
    }

    #[test]
    fn process_header_pins_layout_constants_and_sizes() {
        use core::mem::offset_of;
        use tairix_abi::{
            ProcessStartHeader, StringSlot, PROCESS_START_MAGIC, PROCESS_START_MAX_STRINGS,
            PROCESS_START_MAX_STRING_LEN, PROCESS_START_MAX_TOTAL_LEN,
        };
        let h = body("tairix_process.h");
        assert!(h.contains("#ifndef TAIRIX_PROCESS_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("typedef struct tairix_process_start_header {"),
            "start-header struct"
        );
        assert!(
            h.contains("typedef struct tairix_string_slot {"),
            "string-slot struct"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        let expected = [
            format!("#define TAIRIX_PROCESS_START_MAGIC {PROCESS_START_MAGIC:#x}u"),
            format!("#define TAIRIX_PROCESS_START_MAX_STRINGS {PROCESS_START_MAX_STRINGS}u"),
            format!("#define TAIRIX_PROCESS_START_MAX_STRING_LEN {PROCESS_START_MAX_STRING_LEN}u"),
            format!(
                "#define TAIRIX_PROCESS_START_MAX_TOTAL_LEN ((uint64_t){PROCESS_START_MAX_TOTAL_LEN}ull)"
            ),
            format!(
                "#define TAIRIX_PROCESS_START_HEADER_WIRE_LEN {}u",
                ProcessStartHeader::WIRE_LEN
            ),
            format!("#define TAIRIX_STRING_SLOT_WIRE_LEN {}u", StringSlot::WIRE_LEN),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // The C struct mirrors the #[repr(C)] Rust layout (no trailing pad).
        assert_eq!(
            core::mem::size_of::<ProcessStartHeader>(),
            ProcessStartHeader::WIRE_LEN,
            "ProcessStartHeader repr(C) size equals wire len"
        );
        assert_eq!(
            c_field_offsets(&h, "tairix_process_start_header"),
            named(&[
                ("magic", offset_of!(ProcessStartHeader, magic)),
                ("abi_version", offset_of!(ProcessStartHeader, abi_version)),
                ("arg_count", offset_of!(ProcessStartHeader, arg_count)),
                ("env_count", offset_of!(ProcessStartHeader, env_count)),
                ("total_len", offset_of!(ProcessStartHeader, total_len)),
                ("canary", offset_of!(ProcessStartHeader, canary)),
                ("cpu_features", offset_of!(ProcessStartHeader, cpu_features)),
                ("heap_base", offset_of!(ProcessStartHeader, heap_base)),
                ("heap_len", offset_of!(ProcessStartHeader, heap_len)),
            ])
        );
        assert_eq!(
            core::mem::size_of::<StringSlot>(),
            StringSlot::WIRE_LEN,
            "StringSlot repr(C) size equals wire len"
        );
    }

    #[test]
    fn sysinfo_header_pins_layout_constants_and_discriminants() {
        use tairix_abi::{
            KernelMemoryStats, MountRecord, PageRequest, ProcessRecord, ProcessState,
            ResourceLimitRecord, SysinfoQueryId, SysinfoRequestHeader, SystemIdentity, Uptime,
            ENCODED_QUERY_TABLE_LEN, HOSTNAME_MAX, MACHINE_ID_LEN, MEMORY_CLASS_COUNT,
            MOUNT_FSTYPE_MAX, MOUNT_SOURCE_MAX, MOUNT_TARGET_MAX, PROCESS_NAME_MAX,
            RESOURCE_LIMITS_REPORT_LEN, SYSINFO_MAX_PAYLOAD_LEN, SYSINFO_QUERY_NAME_MAX,
            SYSINFO_QUERY_RECORD_LEN, SYSINFO_REQUEST_MAGIC, SYSINFO_VERSION_CURRENT,
            SYSINFO_VERSION_V1,
        };
        let h = body("tairix_sysinfo.h");
        assert!(h.contains("#ifndef TAIRIX_SYSINFO_H"), "guard present");
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        assert!(
            h.contains("#include \"tairix_time.h\""),
            "time header included for tairix_uptime"
        );
        assert!(
            h.contains("#include \"tairix_rlimit.h\""),
            "rlimit header included for tairix_resource_limit_t"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        let expected = [
            format!("#define TAIRIX_SYSINFO_VERSION_V1 {SYSINFO_VERSION_V1}u"),
            format!("#define TAIRIX_SYSINFO_VERSION_CURRENT {SYSINFO_VERSION_CURRENT}u"),
            format!("#define TAIRIX_SYSINFO_REQUEST_MAGIC {SYSINFO_REQUEST_MAGIC:#x}u"),
            format!("#define TAIRIX_SYSINFO_MAX_PAYLOAD_LEN {SYSINFO_MAX_PAYLOAD_LEN}u"),
            format!(
                "#define TAIRIX_SYSINFO_QUERY_ID_MAX {}u",
                SysinfoQueryId::MAX
            ),
            format!("#define TAIRIX_SYSINFO_QUERY_NAME_MAX {SYSINFO_QUERY_NAME_MAX}u"),
            format!("#define TAIRIX_SYSINFO_QUERY_RECORD_LEN {SYSINFO_QUERY_RECORD_LEN}u"),
            format!("#define TAIRIX_SYSINFO_ENCODED_QUERY_TABLE_LEN {ENCODED_QUERY_TABLE_LEN}u"),
            format!(
                "#define TAIRIX_SYSINFO_QUERY_SELF_PROCESS_LIST ((uint16_t){}u)",
                SysinfoQueryId::SELF_PROCESS_LIST.as_u16()
            ),
            format!(
                "#define TAIRIX_SYSINFO_QUERY_MOUNT_LIST ((uint16_t){}u)",
                SysinfoQueryId::MOUNT_LIST.as_u16()
            ),
            format!(
                "#define TAIRIX_PROCESS_STATE_RUNNABLE ((uint8_t){}u)",
                ProcessState::Runnable as u8
            ),
            format!(
                "#define TAIRIX_PROCESS_STATE_STOPPED ((uint8_t){}u)",
                ProcessState::Stopped as u8
            ),
            format!("#define TAIRIX_PROCESS_NAME_MAX {PROCESS_NAME_MAX}u"),
            format!("#define TAIRIX_MACHINE_ID_LEN {MACHINE_ID_LEN}u"),
            format!("#define TAIRIX_HOSTNAME_MAX {HOSTNAME_MAX}u"),
            format!("#define TAIRIX_MOUNT_SOURCE_MAX {MOUNT_SOURCE_MAX}u"),
            format!("#define TAIRIX_MOUNT_TARGET_MAX {MOUNT_TARGET_MAX}u"),
            format!("#define TAIRIX_MOUNT_FSTYPE_MAX {MOUNT_FSTYPE_MAX}u"),
            format!(
                "#define TAIRIX_VOLUME_TITLE_MAX {}u",
                tairix_abi::driver::filesystem::VOLUME_TITLE_MAX
            ),
            format!("#define TAIRIX_MEMORY_CLASS_COUNT {MEMORY_CLASS_COUNT}u"),
            format!(
                "#define TAIRIX_SYSINFO_REQUEST_HEADER_WIRE_LEN {}u",
                SysinfoRequestHeader::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_PAGE_REQUEST_WIRE_LEN {}u",
                PageRequest::WIRE_LEN
            ),
            format!("#define TAIRIX_PAGE_REQUEST_FRESH {}u", PageRequest::FRESH),
            format!(
                "#define TAIRIX_PROCESS_RECORD_WIRE_LEN {}u",
                ProcessRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_KERNEL_MEMORY_STATS_WIRE_LEN {}u",
                KernelMemoryStats::WIRE_LEN
            ),
            format!("#define TAIRIX_UPTIME_WIRE_LEN {}u", Uptime::WIRE_LEN),
            format!(
                "#define TAIRIX_SYSTEM_IDENTITY_WIRE_LEN {}u",
                SystemIdentity::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_MOUNT_RECORD_WIRE_LEN {}u",
                MountRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_SYSINFO_QUERY_RESOURCE_LIMITS ((uint16_t){}u)",
                SysinfoQueryId::RESOURCE_LIMITS.as_u16()
            ),
            format!(
                "#define TAIRIX_RESOURCE_LIMIT_RECORD_WIRE_LEN {}u",
                ResourceLimitRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_SYSINFO_RESOURCE_LIMITS_REPORT_LEN {RESOURCE_LIMITS_REPORT_LEN}u"
            ),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
    }

    /// Each record's C fields lie where `lib/abi` lays them out, in its
    /// order: size and alignment alone would not notice two fields of one
    /// width swapped.
    #[test]
    fn sysinfo_record_fields_lie_where_lib_abi_lays_them_out() {
        use core::mem::offset_of;
        use tairix_abi::sysinfo::{
            DmaGroupRecord, DmaNodeRecord, DmaUnitRecord, PageRequest, SysinfoRequestHeader,
        };
        let h = body("tairix_sysinfo.h");
        assert_eq!(
            c_field_offsets(&h, "tairix_sysinfo_request_header"),
            named(&[
                ("magic", offset_of!(SysinfoRequestHeader, magic)),
                ("version", offset_of!(SysinfoRequestHeader, version)),
                ("flags", offset_of!(SysinfoRequestHeader, flags)),
                ("query", offset_of!(SysinfoRequestHeader, query)),
                ("payload_len", offset_of!(SysinfoRequestHeader, payload_len)),
            ])
        );
        assert_eq!(
            c_field_offsets(&h, "tairix_page_request"),
            named(&[
                ("offset", offset_of!(PageRequest, offset)),
                ("limit", offset_of!(PageRequest, limit)),
                ("flags", offset_of!(PageRequest, flags)),
                ("walk", offset_of!(PageRequest, walk)),
            ])
        );
        assert_eq!(
            c_field_offsets(&h, "tairix_dma_unit_record"),
            named(&[
                ("node", offset_of!(DmaUnitRecord, node)),
                ("family", offset_of!(DmaUnitRecord, family)),
                ("state", offset_of!(DmaUnitRecord, state)),
                ("faults", offset_of!(DmaUnitRecord, faults)),
                ("tables", offset_of!(DmaUnitRecord, tables)),
                ("owners", offset_of!(DmaUnitRecord, owners)),
                (
                    "firmware_streams",
                    offset_of!(DmaUnitRecord, firmware_streams)
                ),
                (
                    "faults_recorded",
                    offset_of!(DmaUnitRecord, faults_recorded)
                ),
                ("faults_dropped", offset_of!(DmaUnitRecord, faults_dropped)),
                (
                    "streams_silenced",
                    offset_of!(DmaUnitRecord, streams_silenced)
                ),
            ])
        );
        assert_eq!(
            c_field_offsets(&h, "tairix_dma_group_record"),
            named(&[
                ("unit", offset_of!(DmaGroupRecord, unit)),
                ("group", offset_of!(DmaGroupRecord, group)),
                ("holder", offset_of!(DmaGroupRecord, holder)),
                ("state", offset_of!(DmaGroupRecord, state)),
                ("generation", offset_of!(DmaGroupRecord, generation)),
            ])
        );
        assert_eq!(
            c_field_offsets(&h, "tairix_dma_node_record"),
            named(&[
                ("node", offset_of!(DmaNodeRecord, node)),
                ("unit", offset_of!(DmaNodeRecord, unit)),
                ("group", offset_of!(DmaNodeRecord, group)),
                ("state", offset_of!(DmaNodeRecord, state)),
                ("streams", offset_of!(DmaNodeRecord, streams)),
                ("generation", offset_of!(DmaNodeRecord, generation)),
                ("mappings", offset_of!(DmaNodeRecord, mappings)),
                ("mapped_bytes", offset_of!(DmaNodeRecord, mapped_bytes)),
            ])
        );
    }

    /// The filesystem records' C fields lie where `lib/abi` lays them out, so
    /// a field added on one side and not the other is caught even where it
    /// leaves the size unchanged.
    #[test]
    fn filesystem_record_fields_lie_where_lib_abi_lays_them_out() {
        use core::mem::{align_of, offset_of, size_of};
        use tairix_abi::driver::filesystem::{DirEntry, NodeInfo, NodeTimes};
        let h = body("tairix_driver.h");
        let times = [(
            "tairix_node_times_t",
            size_of::<NodeTimes>(),
            align_of::<NodeTimes>(),
        )];
        assert_eq!(
            c_field_offsets_with(&h, "tairix_node_info", &times),
            named(&[
                ("kind", offset_of!(NodeInfo, kind)),
                ("nlink", offset_of!(NodeInfo, nlink)),
                ("ino", offset_of!(NodeInfo, ino)),
                ("size", offset_of!(NodeInfo, size)),
                ("allocated", offset_of!(NodeInfo, allocated)),
                ("times", offset_of!(NodeInfo, times)),
                ("content_gen", offset_of!(NodeInfo, content_gen)),
            ])
        );
        let info = [(
            "tairix_node_info_t",
            size_of::<NodeInfo>(),
            align_of::<NodeInfo>(),
        )];
        assert_eq!(
            c_field_offsets_with(&h, "tairix_dir_entry", &info),
            named(&[
                ("node", offset_of!(DirEntry, node)),
                ("info", offset_of!(DirEntry, info)),
                ("next_cursor", offset_of!(DirEntry, next_cursor)),
            ])
        );
    }

    /// `(name, offset)` pairs as [`c_field_offsets`] reports them.
    fn named(fields: &[(&str, usize)]) -> Vec<(String, usize)> {
        fields
            .iter()
            .map(|&(name, at)| (name.to_owned(), at))
            .collect()
    }

    /// The fields of `typedef struct <tag>` in `header`, reserved padding left
    /// out, at the offsets a C compiler lays them out at. The struct may name
    /// only fixed-width integers and arrays of them.
    fn c_field_offsets(header: &str, tag: &str) -> Vec<(String, usize)> {
        c_field_offsets_with(header, tag, &[])
    }

    /// [`c_field_offsets`] for a struct holding other published structs, each
    /// named in `nested` with its size and alignment.
    fn c_field_offsets_with(
        header: &str,
        tag: &str,
        nested: &[(&str, usize, usize)],
    ) -> Vec<(String, usize)> {
        let open = format!("typedef struct {tag} {{");
        let start = header.find(&open).expect("the typedef is published") + open.len();
        let end = start + header[start..].find('}').expect("the typedef closes");
        let mut at = 0;
        let mut fields = Vec::new();
        for decl in header[start..end].split(';').map(str::trim) {
            let Some((ty, name)) = decl.split_once(' ') else {
                continue;
            };
            let (width, align) = match ty {
                "uint8_t" => (1, 1),
                "uint16_t" => (2, 2),
                "uint32_t" | "int32_t" => (4, 4),
                "uint64_t" | "int64_t" => (8, 8),
                other => nested.iter().find(|(name, ..)| *name == other).map_or_else(
                    || panic!("`{other}` in {tag} has no stated layout"),
                    |&(_, size, align)| (size, align),
                ),
            };
            let (name, count) = name.split_once('[').map_or((name, 1), |(name, count)| {
                let count = count.trim_end_matches(']').parse().expect("array length");
                (name, count)
            });
            at = usize::next_multiple_of(at, align);
            if !name.starts_with("reserved") {
                fields.push((name.to_owned(), at));
            }
            at += width * count;
        }
        fields
    }

    /// The DMA records' wire sizes and discriminants are read from `lib/abi`,
    /// and each record's wire image is its in-memory one, so a C client reads
    /// a reply by casting it.
    #[test]
    fn sysinfo_header_publishes_the_dma_records() {
        use tairix_abi::sysinfo::{
            DmaGroupRecord, DmaNodeRecord, DmaOwnerState, DmaUnitFamily, DmaUnitRecord,
        };
        let h = body("tairix_sysinfo.h");
        for line in [
            format!(
                "#define TAIRIX_DMA_UNIT_RECORD_WIRE_LEN {}u",
                DmaUnitRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_DMA_GROUP_RECORD_WIRE_LEN {}u",
                DmaGroupRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_DMA_NODE_RECORD_WIRE_LEN {}u",
                DmaNodeRecord::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_DMA_UNIT_FAMILY_VIRTIO_MMIO ((uint8_t){}u)",
                DmaUnitFamily::VirtioMmio as u8
            ),
            format!(
                "#define TAIRIX_DMA_OWNER_STATE_UNCONFIRMED ((uint8_t){}u)",
                DmaOwnerState::Unconfirmed as u8
            ),
            format!(
                "#define TAIRIX_DMA_UNIT_STATE_UNSNOOPED ((uint8_t){}u)",
                tairix_abi::sysinfo::DmaUnitState::Unsnooped as u8
            ),
            format!(
                "#define TAIRIX_DMA_UNIT_STATE_NO_DMA_WINDOW ((uint8_t){}u)",
                tairix_abi::sysinfo::DmaUnitState::NoDmaWindow as u8
            ),
            format!(
                "#define TAIRIX_DMA_UNIT_STATE_NO_WIDTH ((uint8_t){}u)",
                tairix_abi::sysinfo::DmaUnitState::NoWidth as u8
            ),
        ] {
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
        for (size, wire) in [
            (
                core::mem::size_of::<DmaUnitRecord>(),
                DmaUnitRecord::WIRE_LEN,
            ),
            (
                core::mem::size_of::<DmaGroupRecord>(),
                DmaGroupRecord::WIRE_LEN,
            ),
            (
                core::mem::size_of::<DmaNodeRecord>(),
                DmaNodeRecord::WIRE_LEN,
            ),
        ] {
            assert_eq!(size, wire, "a DMA record's wire image is its layout");
        }
    }

    /// A C client sizes its reply buffer and its list pages from these, so
    /// each is read from `lib/abi`, never re-typed.
    #[test]
    fn sysinfo_header_publishes_the_reply_bounds() {
        let h = body("tairix_sysinfo.h");
        for line in [
            format!(
                "#define TAIRIX_SYSINFO_MAX_REPLY {}u",
                tairix_abi::sysinfo::SYSINFO_MAX_REPLY
            ),
            format!("#define TAIRIX_SYSINFO_REPLY_STATUS_LEN {SYSINFO_REPLY_STATUS_LEN}u"),
            format!("#define TAIRIX_SYSINFO_REPLY_PAYLOAD_MAX {SYSINFO_REPLY_PAYLOAD_MAX}u"),
        ] {
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
    }

    #[test]
    fn sysinfo_header_declares_every_record_typedef() {
        let h = body("tairix_sysinfo.h");
        for typedef in [
            "typedef struct tairix_sysinfo_request_header {",
            "typedef struct tairix_page_request {",
            "typedef struct tairix_process_record {",
            "typedef struct tairix_kernel_memory_stats {",
            "typedef struct tairix_uptime {",
            "typedef struct tairix_system_identity {",
            "typedef struct tairix_mount_record {",
            "typedef struct tairix_resource_limit_record {",
            "typedef struct tairix_user_directory_record {",
        ] {
            assert!(h.contains(typedef), "missing `{typedef}` in:\n{h}");
        }
    }

    /// A process record's flag byte is only readable from C if the header
    /// publishes its bits and places the byte where the Rust record keeps it.
    #[test]
    fn sysinfo_header_publishes_the_process_flag_bits() {
        let h = body("tairix_sysinfo.h");
        let line =
            format!("#define TAIRIX_PROCESS_FLAG_SANDBOXED ((uint8_t){PROCESS_FLAG_SANDBOXED}u)");
        assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        assert!(
            h.contains(concat!(
                "    uint8_t cpu;\n",
                "    uint8_t flags;\n",
                "    uint32_t priority;\n",
            )),
            "flags byte out of place in:\n{h}"
        );
    }

    /// A mount record's medium is only readable from C if the header
    /// publishes the record's layout, so each `tairix_blk_medium_t` field is
    /// pinned to the byte the `lib/abi` encoder writes it at, every published
    /// value to the encoder's, and the record to its place between the
    /// availability state and the usage block.
    #[test]
    fn sysinfo_header_publishes_the_medium_record() {
        use tairix_abi::blkio::{
            BlkForm, BlkMedium, BlkRemovability, BlkRemovabilityEvidence, BlkRotation,
            BlkRotationEvidence, BlkTransport, BLK_MEDIUM_LEN,
        };
        let h = body("tairix_sysinfo.h");
        assert!(
            h.contains(concat!(
                "typedef struct tairix_blk_medium {\n",
                "    uint8_t transport;\n",
                "    uint8_t rotation;\n",
                "    uint8_t rotation_evidence;\n",
                "    uint8_t removability;\n",
                "    uint8_t removability_evidence;\n",
                "    uint8_t form;\n",
                "    uint16_t rpm;\n",
                "} tairix_blk_medium_t;\n",
            )),
            "medium record layout: {h}"
        );
        assert_eq!(BLK_MEDIUM_LEN, 8, "the C view is eight bytes");
        let medium = BlkMedium::of_transport(BlkTransport::Usb)
            .with_rotation(BlkRotation::from_rate_field(
                0x1C20,
                BlkRotationEvidence::AtaIdentify,
            ))
            .with_removability(BlkRemovability::Fixed(BlkRemovabilityEvidence::Inquiry));
        let record = BlkMedium::encode(Some(medium));
        let field = |name: &str, value: u8| {
            let line = format!("#define TAIRIX_{name} ((uint8_t){value}u)");
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        };
        field("BLK_TRANSPORT_USB", record[0]);
        field("BLK_ROTATION_ROTATING", record[1]);
        field("BLK_ROTATION_EVIDENCE_ATA_IDENTIFY", record[2]);
        field("BLK_REMOVABILITY_FIXED", record[3]);
        field("BLK_REMOVABILITY_EVIDENCE_INQUIRY", record[4]);
        field("BLK_FORM_UNSPECIFIED", record[5]);
        field(
            "BLK_FORM_FLOPPY_DISK",
            BlkMedium::encode(Some(medium.with_form(BlkForm::FloppyDisk)))[5],
        );
        assert_eq!(u16::from_le_bytes([record[6], record[7]]), 0x1C20, "rpm");
        field("BLK_TRANSPORT_UNDECLARED", BlkMedium::encode(None)[0]);
        for transport in BlkTransport::ALL {
            assert!(
                h.contains(&format!(
                    "TAIRIX_BLK_TRANSPORT_{}",
                    format!("{transport:?}").to_ascii_uppercase()
                )),
                "{transport:?} has no constant"
            );
        }
        assert!(
            h.contains(concat!(
                "    uint8_t availability;\n",
                "    tairix_blk_medium_t medium;\n",
                "    tairix_volume_stats_t usage;\n",
            )),
            "mount record medium placement: {h}"
        );
    }

    /// The naturally-aligned `#[repr(C)]` in-memory pins for the sysinfo
    /// wire types (the separate `*_WIRE_LEN` macros give the packed wire
    /// size), shared by `sysinfo_header_struct_layout_matches_lib_abi`.
    fn sysinfo_struct_pins() -> [(&'static str, usize, usize, usize, usize); 9] {
        use tairix_abi::{
            KernelMemoryStats, MountRecord, PageRequest, ProcessRecord, ResourceLimitRecord,
            SysinfoRequestHeader, SystemIdentity, Uptime, UserDirectoryRecord,
        };
        [
            (
                "SysinfoRequestHeader",
                core::mem::size_of::<SysinfoRequestHeader>(),
                16,
                core::mem::align_of::<SysinfoRequestHeader>(),
                4,
            ),
            (
                "PageRequest",
                core::mem::size_of::<PageRequest>(),
                12,
                core::mem::align_of::<PageRequest>(),
                4,
            ),
            (
                "ProcessRecord",
                core::mem::size_of::<ProcessRecord>(),
                136,
                core::mem::align_of::<ProcessRecord>(),
                8,
            ),
            (
                "KernelMemoryStats",
                core::mem::size_of::<KernelMemoryStats>(),
                88,
                core::mem::align_of::<KernelMemoryStats>(),
                8,
            ),
            (
                "Uptime",
                core::mem::size_of::<Uptime>(),
                32,
                core::mem::align_of::<Uptime>(),
                8,
            ),
            (
                "SystemIdentity",
                core::mem::size_of::<SystemIdentity>(),
                88,
                core::mem::align_of::<SystemIdentity>(),
                2,
            ),
            (
                "MountRecord",
                core::mem::size_of::<MountRecord>(),
                504,
                core::mem::align_of::<MountRecord>(),
                8,
            ),
            (
                "ResourceLimitRecord",
                core::mem::size_of::<ResourceLimitRecord>(),
                32,
                core::mem::align_of::<ResourceLimitRecord>(),
                8,
            ),
            (
                "UserDirectoryRecord",
                core::mem::size_of::<UserDirectoryRecord>(),
                44,
                core::mem::align_of::<UserDirectoryRecord>(),
                4,
            ),
        ]
    }

    /// The directory and account frames' in-memory pins, split out so
    /// neither table outgrows the function-length bar.
    fn account_struct_pins() -> [(&'static str, usize, usize, usize, usize); 2] {
        use tairix_abi::{GroupDirectoryRecord, SelfAccountRecord};
        [
            (
                "GroupDirectoryRecord",
                core::mem::size_of::<GroupDirectoryRecord>(),
                40,
                core::mem::align_of::<GroupDirectoryRecord>(),
                4,
            ),
            (
                "SelfAccountRecord",
                core::mem::size_of::<SelfAccountRecord>(),
                432,
                core::mem::align_of::<SelfAccountRecord>(),
                4,
            ),
        ]
    }

    #[test]
    fn sysinfo_header_struct_layout_matches_lib_abi() {
        use tairix_abi::{ProcessState, SysinfoQueryId};
        for (name, size, want_size, align, want_align) in sysinfo_struct_pins()
            .into_iter()
            .chain(account_struct_pins())
        {
            assert_eq!(size, want_size, "{name} repr(C) size");
            assert_eq!(align, want_align, "{name} repr(C) align");
        }
        // The well-known query ids and process-state discriminants are frozen.
        assert_eq!(
            SysinfoQueryId::SELF_PROCESS_LIST.as_u16(),
            0,
            "self list id"
        );
        assert_eq!(SysinfoQueryId::MOUNT_LIST.as_u16(), 6, "mount list id");
        assert_eq!(
            SysinfoQueryId::RESOURCE_LIMITS.as_u16(),
            7,
            "resource limits id"
        );
        assert_eq!(ProcessState::Runnable as u8, 0, "Runnable discriminant");
        assert_eq!(ProcessState::Stopped as u8, 4, "Stopped discriminant");
    }

    #[test]
    fn driver_header_pins_layout_constants_and_discriminants() {
        let h = body("tairix_driver.h");
        assert!(h.contains("#ifndef TAIRIX_DRIVER_H"), "guard present");
        assert!(h.contains("#define TAIRIX_DRIVER_EXIT_DEVICE_FAULT ((int32_t)85)"));
        assert!(h.contains("#define TAIRIX_DRIVER_EXIT_DECLINED ((int32_t)0)"));
        assert!(h.contains("#include <stdint.h>"), "stdint included");
        // Reuses the syscall-table-hash length from the manifest header (no
        // re-declaration;).
        assert!(
            h.contains("#include \"tairix_manifest.h\""),
            "manifest header included for TAIRIX_SYSCALL_TABLE_HASH_LEN: {h}"
        );
        assert!(
            h.contains("typedef struct tairix_driver_manifest {"),
            "manifest struct mirror: {h}"
        );
        // The bind-table entry embeds the hwtree match key, so the header
        // pulls in tairix_hwtree.h rather than re-declaring it.
        assert!(
            h.contains("#include \"tairix_hwtree.h\""),
            "hwtree header included for tairix_hw_match_key_t: {h}"
        );
        assert!(
            h.contains("typedef struct tairix_driver_bind_key {"),
            "bind-key struct mirror: {h}"
        );
        // Values are read from lib/abi, never re-typed: assert they match.
        let expected = [
            format!("#define TAIRIX_DRIVER_MANIFEST_MAGIC {DRIVER_MANIFEST_MAGIC:#x}u"),
            format!(
                "#define TAIRIX_DRIVER_MANIFEST_MAX_CAPABILITIES {DRIVER_MANIFEST_MAX_CAPABILITIES}u"
            ),
            format!("#define TAIRIX_DRIVER_MANIFEST_MAX_BIND_KEYS {DRIVER_MANIFEST_MAX_BIND_KEYS}u"),
            format!("#define TAIRIX_DRIVER_SIGNER_PUBKEY_LEN {DRIVER_SIGNER_PUBKEY_LEN}u"),
            format!("#define TAIRIX_DRIVER_SIGNATURE_LEN {DRIVER_SIGNATURE_LEN}u"),
            format!(
                "#define TAIRIX_DRIVER_MANIFEST_WIRE_LEN {}u",
                DriverManifest::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_DRIVER_BIND_KEY_WIRE_LEN {}u",
                DriverBindKey::WIRE_LEN
            ),
            format!(
                "#define TAIRIX_DRIVER_KIND_USER_SPACE ((uint8_t){}u)",
                DriverKind::UserSpace.as_u8()
            ),
            format!(
                "#define TAIRIX_DRIVER_KIND_IN_KERNEL ((uint8_t){}u)",
                DriverKind::InKernel.as_u8()
            ),
            format!(
                "#define TAIRIX_BUFFER_CLASS_NON_SENSITIVE ((uint8_t){}u)",
                BufferClass::NonSensitive.as_u8()
            ),
            format!(
                "#define TAIRIX_BUFFER_CLASS_SENSITIVE ((uint8_t){}u)",
                BufferClass::Sensitive.as_u8()
            ),
            format!(
                "#define TAIRIX_DRIVER_HANDLE_NONE ((uint64_t){}ull)",
                DriverHandle::NONE.as_u64()
            ),
            format!(
                "#define TAIRIX_DRIVER_ERROR_PERMISSION_DENIED ((int32_t){})",
                DriverError::PermissionDenied.as_i32()
            ),
            format!(
                "#define TAIRIX_DRIVER_ERROR_NO_SPACE ((int32_t){})",
                DriverError::NoSpace.as_i32()
            ),
            format!("#define TAIRIX_DRIVER_REGISTER_REPLY_MAGIC {DRIVER_REGISTER_REPLY_MAGIC:#x}u"),
            format!("#define TAIRIX_DRIVER_REGISTER_STATUS_OK ((int32_t){DRIVER_REGISTER_STATUS_OK})"),
            format!(
                "#define TAIRIX_DRIVER_REGISTER_REPLY_WIRE_LEN {}u",
                DriverRegisterReply::WIRE_LEN
            ),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // The C struct mirrors the #[repr(C)] Rust layout with no trailing
        // padding, so the in-memory size equals the packed wire size.
        assert_eq!(
            core::mem::size_of::<DriverManifest>(),
            DriverManifest::WIRE_LEN,
            "DriverManifest repr(C) size == wire size"
        );
        assert_eq!(
            core::mem::size_of::<DriverRegisterReply>(),
            DriverRegisterReply::WIRE_LEN,
            "DriverRegisterReply repr(C) size == wire size"
        );
        assert_eq!(
            core::mem::size_of::<DriverBindKey>(),
            DriverBindKey::WIRE_LEN,
            "DriverBindKey repr(C) size == wire size"
        );
    }

    #[test]
    fn driver_header_pins_submodule_constants_and_discriminants() {
        use tairix_abi::driver::display::{DisplayFormat, DisplayPower};
        use tairix_abi::driver::filesystem::{MountFlags, NodeId, NodeKind};
        use tairix_abi::driver::input::InputEventKind;
        use tairix_abi::{VIRTIO_PCI_CFG_COMMON, VIRTIO_PCI_CFG_PCI, VIRTIO_PCI_VENDOR_ID};

        let h = body("tairix_driver.h");
        // NodeTimes mirrors tairix_time64_t, so the header must pull in time.
        assert!(
            h.contains("#include \"tairix_time.h\""),
            "time header included for tairix_time64_t: {h}"
        );
        // Every value/discriminant is read from lib/abi, never re-typed.
        let expected = [
            format!("#define TAIRIX_VIRTIO_PCI_VENDOR_ID ((uint16_t){VIRTIO_PCI_VENDOR_ID:#x}u)"),
            format!("#define TAIRIX_VIRTIO_PCI_CFG_COMMON ((uint8_t){VIRTIO_PCI_CFG_COMMON}u)"),
            format!("#define TAIRIX_VIRTIO_PCI_CFG_PCI ((uint8_t){VIRTIO_PCI_CFG_PCI}u)"),
            format!(
                "#define TAIRIX_MOUNT_FLAG_READ_ONLY ((uint32_t){:#x}u)",
                MountFlags::READ_ONLY.bits()
            ),
            format!(
                "#define TAIRIX_MOUNT_FLAG_NOEXEC ((uint32_t){:#x}u)",
                MountFlags::NOEXEC.bits()
            ),
            format!(
                "#define TAIRIX_MOUNT_FLAG_KNOWN_MASK ((uint32_t){:#x}u)",
                MountFlags::KNOWN_MASK.bits()
            ),
            format!(
                "#define TAIRIX_NODE_ID_NONE ((uint64_t){}ull)",
                NodeId::NONE.raw()
            ),
            format!(
                "#define TAIRIX_DISPLAY_FORMAT_RGBA8888 ((uint8_t){}u)",
                DisplayFormat::Rgba8888.as_u8()
            ),
            format!(
                "#define TAIRIX_DISPLAY_FORMAT_BGRA8888 ((uint8_t){}u)",
                DisplayFormat::Bgra8888.as_u8()
            ),
            format!(
                "#define TAIRIX_DISPLAY_POWER_ON ((uint8_t){}u)",
                DisplayPower::On.as_u8()
            ),
            format!(
                "#define TAIRIX_DISPLAY_POWER_OFF ((uint8_t){}u)",
                DisplayPower::Off.as_u8()
            ),
            format!(
                "#define TAIRIX_NODE_KIND_DIRECTORY ((uint8_t){}u)",
                NodeKind::Directory as u8
            ),
            format!(
                "#define TAIRIX_NODE_KIND_REGULAR_FILE ((uint8_t){}u)",
                NodeKind::RegularFile as u8
            ),
            format!(
                "#define TAIRIX_INPUT_EVENT_KIND_KEY ((uint8_t){}u)",
                InputEventKind::Key.as_u8()
            ),
            format!(
                "#define TAIRIX_INPUT_EVENT_KIND_SCROLL ((uint8_t){}u)",
                InputEventKind::Scroll.as_u8()
            ),
        ];
        for line in &expected {
            assert!(h.contains(line), "missing `{line}` in:\n{h}");
        }
        // The driver input-event kinds must stay disjoint from the windowing
        // input kinds in tairix_input.h (different ABIs).
        assert!(
            !body("tairix_input.h").contains("TAIRIX_INPUT_EVENT_KIND_"),
            "driver input-event kinds must not leak into tairix_input.h"
        );
    }

    /// Completeness guard: every `#[repr(C)]` ABI type (and the
    /// `#[repr(transparent)]` `MacAddress`, which the generator emits as a
    /// struct mirror) has a C `typedef` in the header set, and its in-memory
    /// size/align match the frozen `abi-v1` layout. This is the
    /// type-surface analogue of `errno_table_matches_the_frozen_enum`: a new
    /// `#[repr(C)]` type that escapes the C surface, or a layout change,
    /// fails here. Sizes/aligns are pinned for the host (64-bit) target; the
    /// `uintptr_t`-bearing types (`DirEntry`) are register-width by design.
    #[test]
    fn every_repr_c_abi_type_is_represented_in_the_header_set() {
        use core::mem::{align_of, size_of};
        use tairix_abi::driver::block::{BlockGeometry, DiscardCapability, HealthSnapshot};
        use tairix_abi::driver::bus::BusDevice;
        use tairix_abi::driver::display::{
            AccelCaps, BufferId, CursorCaps, DamageRect, DisplayMode, HostedConsole,
        };
        use tairix_abi::driver::filesystem::{DirEntry, NodeInfo, NodeTimes, VolumeStats};
        use tairix_abi::driver::input::InputEvent;
        use tairix_abi::driver::net::MacAddress;
        use tairix_abi::sysinfo::{DmaGroupRecord, DmaNodeRecord, DmaUnitRecord};
        use tairix_abi::{
            AppInfoHeader, DriverBindKey, DriverManifest, Duration64, IpcMessageHeader,
            KernelMemoryStats, LoadHeader, ManifestHeader, MountRecord, PageRequest, PortName,
            ProcessRecord, ProcessStartHeader, ResourceLimit, ResourceLimitRecord, StringSlot,
            SysinfoRequestHeader, SystemIdentity, Time64, Uptime, ViewBindingRecord,
        };

        // (header file, typedef-closing line, type, frozen size, frozen align).
        // One entry per public abi-v1 `#[repr(C)]`/`#[repr(transparent)]` POD type;
        // adding a type without an entry here leaves it unrepresented and fails CI.
        #[rustfmt::skip]
        let registry: &[(&str, &str, usize, usize, usize, usize)] = &[
            ("tairix_time.h", "} tairix_time64_t;", size_of::<Time64>(), 16, align_of::<Time64>(), 8),
            ("tairix_time.h", "} tairix_duration64_t;", size_of::<Duration64>(), 16, align_of::<Duration64>(), 8),
            ("tairix_ipc.h", "} tairix_ipc_message_header_t;", size_of::<IpcMessageHeader>(), 32, align_of::<IpcMessageHeader>(), 8),
            ("tairix_ipc.h", "} tairix_port_name_t;", size_of::<PortName>(), 32, align_of::<PortName>(), 1),
            ("tairix_manifest.h", "} tairix_manifest_header_t;", size_of::<ManifestHeader>(), 144, align_of::<ManifestHeader>(), 4),
            ("tairix_appinfo.h", "} tairix_appinfo_header_t;", size_of::<AppInfoHeader>(), 800, align_of::<AppInfoHeader>(), 4),
            ("tairix_rxe.h", "} tairix_load_header_t;", size_of::<LoadHeader>(), 56, align_of::<LoadHeader>(), 8),
            ("tairix_process.h", "} tairix_process_start_header_t;", size_of::<ProcessStartHeader>(), 56, align_of::<ProcessStartHeader>(), 8),
            ("tairix_process.h", "} tairix_string_slot_t;", size_of::<StringSlot>(), 8, align_of::<StringSlot>(), 4),
            ("tairix_sysinfo.h", "} tairix_sysinfo_request_header_t;", size_of::<SysinfoRequestHeader>(), 16, align_of::<SysinfoRequestHeader>(), 4),
            ("tairix_sysinfo.h", "} tairix_page_request_t;", size_of::<PageRequest>(), 12, align_of::<PageRequest>(), 4),
            ("tairix_sysinfo.h", "} tairix_process_record_t;", size_of::<ProcessRecord>(), 136, align_of::<ProcessRecord>(), 8),
            ("tairix_sysinfo.h", "} tairix_kernel_memory_stats_t;", size_of::<KernelMemoryStats>(), 88, align_of::<KernelMemoryStats>(), 8),
            ("tairix_sysinfo.h", "} tairix_uptime_t;", size_of::<Uptime>(), 32, align_of::<Uptime>(), 8),
            ("tairix_sysinfo.h", "} tairix_load_average_t;", size_of::<LoadAverage>(), 24, align_of::<LoadAverage>(), 4),
            ("tairix_sysinfo.h", "} tairix_system_identity_t;", size_of::<SystemIdentity>(), 88, align_of::<SystemIdentity>(), 2),
            ("tairix_sysinfo.h", "} tairix_mount_record_t;", size_of::<MountRecord>(), 504, align_of::<MountRecord>(), 8),
            ("tairix_sysinfo.h", "} tairix_view_binding_record_t;", size_of::<ViewBindingRecord>(), 160, align_of::<ViewBindingRecord>(), 4),
            ("tairix_sysinfo.h", "} tairix_volume_removal_record_t;", size_of::<VolumeRemovalRecord>(), 32, align_of::<VolumeRemovalRecord>(), 8),
            ("tairix_driver.h", "} tairix_volume_stats_t;", size_of::<VolumeStats>(), 48, align_of::<VolumeStats>(), 8),
            ("tairix_driver.h", "} tairix_driver_manifest_t;", size_of::<DriverManifest>(), 140, align_of::<DriverManifest>(), 4),
            ("tairix_driver.h", "} tairix_driver_bind_key_t;", size_of::<DriverBindKey>(), 80, align_of::<DriverBindKey>(), 4),
            ("tairix_driver.h", "} tairix_driver_register_reply_t;", size_of::<DriverRegisterReply>(), 24, align_of::<DriverRegisterReply>(), 8),
            ("tairix_driver.h", "} tairix_block_geometry_t;", size_of::<BlockGeometry>(), 16, align_of::<BlockGeometry>(), 8),
            ("tairix_driver.h", "} tairix_discard_capability_t;", size_of::<DiscardCapability>(), 24, align_of::<DiscardCapability>(), 8),
            ("tairix_driver.h", "} tairix_health_snapshot_t;", size_of::<HealthSnapshot>(), 64, align_of::<HealthSnapshot>(), 8),
            ("tairix_driver.h", "} tairix_bus_device_t;", size_of::<BusDevice>(), 24, align_of::<BusDevice>(), 8),
            ("tairix_driver.h", "} tairix_display_mode_t;", size_of::<DisplayMode>(), 16, align_of::<DisplayMode>(), 4),
            ("tairix_driver.h", "} tairix_accel_caps_t;", size_of::<AccelCaps>(), 16, align_of::<AccelCaps>(), 4),
            ("tairix_driver.h", "} tairix_cursor_caps_t;", size_of::<CursorCaps>(), 8, align_of::<CursorCaps>(), 4),
            ("tairix_driver.h", "} tairix_buffer_id_t;", size_of::<BufferId>(), 4, align_of::<BufferId>(), 4),
            ("tairix_driver.h", "} tairix_damage_rect_t;", size_of::<DamageRect>(), 16, align_of::<DamageRect>(), 4),
            ("tairix_driver.h", "} tairix_hosted_console_t;", size_of::<HostedConsole>(), 16, align_of::<HostedConsole>(), 8),
            ("tairix_driver.h", "} tairix_node_info_t;", size_of::<NodeInfo>(), 104, align_of::<NodeInfo>(), 8),
            ("tairix_driver.h", "} tairix_dir_entry_t;", size_of::<DirEntry>(), 120, align_of::<DirEntry>(), 8),
            ("tairix_driver.h", "} tairix_node_times_t;", size_of::<NodeTimes>(), 64, align_of::<NodeTimes>(), 8),
            ("tairix_driver.h", "} tairix_input_event_t;", size_of::<InputEvent>(), 8, align_of::<InputEvent>(), 4),
            ("tairix_driver.h", "} tairix_mac_address_t;", size_of::<MacAddress>(), 6, align_of::<MacAddress>(), 1),
            ("tairix_rlimit.h", "} tairix_resource_limit_t;", size_of::<ResourceLimit>(), 16, align_of::<ResourceLimit>(), 8),
            ("tairix_sysinfo.h", "} tairix_resource_limit_record_t;", size_of::<ResourceLimitRecord>(), 32, align_of::<ResourceLimitRecord>(), 8),
            ("tairix_sysinfo.h", "} tairix_user_directory_record_t;", size_of::<UserDirectoryRecord>(), 44, align_of::<UserDirectoryRecord>(), 4),
            ("tairix_sysinfo.h", "} tairix_dma_unit_record_t;", size_of::<DmaUnitRecord>(), 40, align_of::<DmaUnitRecord>(), 8),
            ("tairix_sysinfo.h", "} tairix_dma_group_record_t;", size_of::<DmaGroupRecord>(), 24, align_of::<DmaGroupRecord>(), 8),
            ("tairix_sysinfo.h", "} tairix_dma_node_record_t;", size_of::<DmaNodeRecord>(), 40, align_of::<DmaNodeRecord>(), 8),
        ];
        // A record with a wire encoder encodes exactly its C layout.
        assert_eq!(DamageRect::WIRE_LEN, size_of::<DamageRect>());
        assert_eq!(HostedConsole::WIRE_LEN, size_of::<HostedConsole>());
        for &(header, typedef, size, want_size, align, want_align) in registry {
            let h = body(header);
            assert!(
                h.contains(typedef),
                "type `{typedef}` is not represented in {header}"
            );
            assert_eq!(size, want_size, "repr(C) size of `{typedef}`");
            assert_eq!(align, want_align, "repr(C) align of `{typedef}`");
        }
    }

    #[test]
    fn every_syscall_has_a_number_and_a_prototype() {
        let h = body("tairix_syscall.h");
        for spec in SYSCALLS {
            let upper = spec.name.to_ascii_uppercase();
            assert!(
                h.contains(&format!("#define TAIRIX_SYS_{upper} ")),
                "missing number macro for {}",
                spec.name
            );
            assert!(
                h.contains(&format!("tairix_sys_{}(", spec.name)),
                "missing prototype for {}",
                spec.name
            );
        }
    }

    /// The C errno table must mirror the [`Errno`] enum exactly: a dense
    /// `1..=N` numbering with no gaps, ending at the highest discriminant the
    /// enum actually defines. Appending a variant to `Errno` without listing
    /// it here therefore fails this test rather than silently dropping the
    /// code from the C view a third-party developer compiles against.
    #[test]
    fn errno_table_matches_the_frozen_enum() {
        for (idx, (_name, errno)) in ERRNO_NAMES.iter().enumerate() {
            let expected = i32::try_from(idx + 1).expect("small index");
            assert_eq!(errno.as_i32(), expected, "errno values must be dense 1..=N");
            assert_eq!(
                Errno::from_i32(expected),
                Some(*errno),
                "every emitted code must decode back to its own variant"
            );
        }
        let last = ERRNO_NAMES
            .last()
            .map(|(_, e)| e.as_i32())
            .expect("errno table is never empty");
        assert_eq!(
            last,
            i32::try_from(ERRNO_NAMES.len()).expect("small table"),
            "errno table must end at its own length"
        );
        assert!(
            Errno::from_i32(last + 1).is_none(),
            "Errno defines discriminant {} but the C table stops at {last}",
            last + 1
        );
    }

    /// The driver-ABI error table is dense and complete, so a variant added
    /// to `lib/abi` cannot silently miss the C view.
    #[test]
    fn driver_error_table_matches_the_enum() {
        for (idx, (_name, err)) in DRIVER_ERROR_NAMES.iter().enumerate() {
            let expected = i32::try_from(idx + 1).expect("small index");
            assert_eq!(
                err.as_i32(),
                expected,
                "driver-error values must be dense 1..=N"
            );
            assert_eq!(
                DriverError::from_i32(expected),
                Ok(*err),
                "every emitted code must decode back to its own variant"
            );
        }
        let last = i32::try_from(DRIVER_ERROR_NAMES.len()).expect("small table");
        assert!(
            DriverError::from_i32(last + 1).is_err(),
            "DriverError defines discriminant {} but the C table stops at {last}",
            last + 1
        );
    }

    /// The header names every write refusal: the emitted set is the run
    /// `lib/abi` decodes from 1, so a code past a gap would escape it.
    #[test]
    fn write_refusal_codes_are_dense_and_each_reaches_the_driver_header() {
        let h = body("tairix_driver.h");
        let count = write_refusals().count();
        assert!(count > 0, "the refusal set is never empty");
        assert!(
            WriteRefusal::from_u8(0).is_err(),
            "0 is never a refusal: the serve offer spells none with it"
        );
        let first_unnamed = u8::try_from(count + 1).expect("small set");
        for raw in first_unnamed..=u8::MAX {
            assert!(
                WriteRefusal::from_u8(raw).is_err(),
                "WriteRefusal decodes {raw} but the C header stops at {count}"
            );
        }
        for refusal in write_refusals() {
            let name = refusal.as_str();
            assert!(
                name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "`{name}` must spell a C identifier"
            );
            let line = format!(
                "#define TAIRIX_WRITE_REFUSAL_{} ((uint8_t){}u)",
                name.to_ascii_uppercase(),
                refusal.as_u8()
            );
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
    }

    /// The `spawn()` attach-block contract is read from `lib/abi`, never
    /// re-typed: the fixed length, the wire kinds, and the typed block
    /// (`plans/SPAWN.md` SP10).
    #[test]
    fn syscall_header_carries_the_spawn_attach_contract() {
        let h = generate_syscall();
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SPAWN_ATTACH_VERSION {}u",
                tairix_abi::SPAWN_ATTACH_VERSION
            )),
            "spawn attach version: {h}"
        );
        assert!(
            h.contains(&format!(
                "#define TAIRIX_SPAWN_ATTACH_LEN {}u",
                tairix_abi::SPAWN_ATTACH_LEN
            )),
            "spawn attach length: {h}"
        );
        for (name, value) in super::SPAWN_FLAGS {
            assert!(
                h.contains(&format!("#define TAIRIX_SPAWN_FLAG_{name} {value}u")),
                "spawn flag {name}: {h}"
            );
        }
        assert_eq!(
            super::SPAWN_FLAGS
                .iter()
                .fold(0, |all, (_, value)| all | value),
            tairix_abi::SPAWN_FLAGS_ALL,
            "every flag there is has a C name"
        );
        assert!(
            h.contains("    uint64_t flags;"),
            "spawn attach flags field: {h}"
        );
        for (name, value) in [
            ("INHERIT", tairix_abi::FD_WIRE_KIND_INHERIT),
            ("INHERIT_SLOT", tairix_abi::FD_WIRE_KIND_INHERIT_SLOT),
            ("CLOSED", tairix_abi::FD_WIRE_KIND_CLOSED),
            ("HANDLE", tairix_abi::FD_WIRE_KIND_HANDLE),
        ] {
            assert!(
                h.contains(&format!("#define TAIRIX_FD_WIRE_{name} {value}u")),
                "fd wire kind {name}: {h}"
            );
        }
        assert!(h.contains("} tairix_fd_wire_t;"), "fd wire struct: {h}");
        for (name, value) in [
            ("INHERIT", tairix_abi::SPAWN_SESSION_INHERIT),
            ("NEW", tairix_abi::SPAWN_SESSION_NEW),
            ("ANCHORED", tairix_abi::SPAWN_SESSION_ANCHORED),
            ("JOIN", tairix_abi::SPAWN_SESSION_JOIN),
        ] {
            assert!(
                h.contains(&format!("#define TAIRIX_SPAWN_SESSION_{name} {value}u")),
                "spawn session kind {name}: {h}"
            );
        }
        assert!(
            h.contains(&format!(
                concat!(
                    "    tairix_fd_wire_t wires[4];\n",
                    "    uint32_t session;\n",
                    "    uint32_t session_reserved;\n",
                    "    uint8_t session_instance[16];\n",
                    "    uint32_t limits_mask;\n",
                    "    uint32_t limits_reserved;\n",
                    "    tairix_resource_limit_t limits[{}];\n",
                    "    uint64_t share;\n",
                    "    uint64_t seat;\n",
                    "    tairix_path_at_t working_directory;\n",
                    "}} tairix_spawn_attach_t;",
                ),
                tairix_abi::LimitKind::COUNT
            )),
            "spawn attach session selector, lowered limits, spawn share and seat: {h}"
        );
        assert!(h.contains("#include \"tairix_rlimit.h\""), "{h}");
        // The struct is the block: its members sum to the encoded length.
        assert_eq!(
            4 + 4
                + 8
                + 8
                + 4 * 8
                + 4
                + 4
                + 16
                + 4
                + 4
                + tairix_abi::LimitKind::COUNT * 16
                + 8
                + 8
                + 16,
            tairix_abi::SPAWN_ATTACH_LEN
        );
    }

    fn assert_line(h: &str, line: &str) {
        assert!(h.contains(line), "missing `{line}` in:\n{h}");
    }

    /// Assert `h` defines `TAIRIX_{name}` as the byte `value`.
    fn assert_byte(h: &str, name: &str, value: u8) {
        assert_line(h, &format!("#define TAIRIX_{name} ((uint8_t){value}u)"));
    }

    /// Assert `h` defines the flag `TAIRIX_{name}` as `value`.
    fn assert_flag(h: &str, name: &str, value: u8) {
        assert_line(h, &format!("#define TAIRIX_{name} ((uint8_t){value:#x}u)"));
    }

    /// Where `field` lies in the struct `tag` declares.
    fn field_at(h: &str, tag: &str, field: &str) -> usize {
        c_field_offsets(h, tag)
            .into_iter()
            .find(|(name, _)| name == field)
            .map_or_else(|| panic!("{tag} has no `{field}`"), |(_, at)| at)
    }

    /// The attach head is the head `lib/abi` encodes, each field at the byte
    /// the encoder writes it at, so a C caller fills the struct in place.
    #[test]
    fn syscall_header_lays_the_attach_head_out_as_lib_abi_encodes_it() {
        use tairix_abi::imageattach::{
            ImageAccess, ImageAttach, IMAGE_ATTACH_FLAG_EXPECTS, IMAGE_ATTACH_FLAG_WRITABLE,
            IMAGE_ATTACH_MAX, IMAGE_ATTACH_VERSION, IMAGE_NO_DIRECTORY,
        };
        use tairix_abi::netattach::{Presentation, ATTACH_HEAD_LEN, NETWORK_ATTACH_MAX};
        use tairix_abi::volume::{VolumeFsType, VolumeFsTypes, VOLUME_NAME_MAX};
        let h = body("tairix_syscall.h");
        let attach = ImageAttach {
            name: Some("vol"),
            presentation: Presentation::Explicit {
                uid: 0x0403_0201,
                gid: 0x0807_0605,
                dir_mode: 0o750,
                file_mode: 0o640,
            },
            access: ImageAccess::Writable,
            target: Some("/Users/ada/disk"),
            expects: VolumeFsTypes::of([VolumeFsType::Affs]),
            adopt: false,
            file_name: None,
        };
        let mut frame = [0; IMAGE_ATTACH_MAX];
        let len = attach.encode(&mut frame).expect("a frame in shape");
        let frame = &frame[..len];
        let at = |field: &str| field_at(&h, "tairix_attach_head", field);
        let word = |field: &str| u16::from_le_bytes([frame[at(field)], frame[at(field) + 1]]);
        let long = |field: &str| {
            let at = at(field);
            u32::from_le_bytes([frame[at], frame[at + 1], frame[at + 2], frame[at + 3]])
        };
        assert_eq!(word("version"), IMAGE_ATTACH_VERSION);
        assert_byte(&h, "PRESENTATION_EXPLICIT", frame[at("presentation")]);
        assert_eq!(
            frame[at("flags")],
            IMAGE_ATTACH_FLAG_WRITABLE | IMAGE_ATTACH_FLAG_EXPECTS
        );
        assert_flag(&h, "IMAGE_ATTACH_FLAG_WRITABLE", IMAGE_ATTACH_FLAG_WRITABLE);
        assert_flag(&h, "IMAGE_ATTACH_FLAG_EXPECTS", IMAGE_ATTACH_FLAG_EXPECTS);
        assert_eq!(long("uid"), 0x0403_0201);
        assert_eq!(long("gid"), 0x0807_0605);
        assert_eq!(word("dir_mode"), 0o750);
        assert_eq!(word("file_mode"), 0o640);
        assert_eq!(usize::from(frame[at("name_len")]), "vol".len());
        assert_eq!(frame[at("pad")], 0);
        let own = long("own");
        assert_eq!(own.count_ones(), 1, "one filesystem expected");
        assert_byte(
            &h,
            "VOLUME_FS_AFFS",
            u8::try_from(own.trailing_zeros()).expect("a bit of a word"),
        );
        assert_eq!(usize::from(word("target_len")), "/Users/ada/disk".len());
        assert_eq!(at("own") + 4, ATTACH_HEAD_LEN, "the head ends at the name");
        assert_eq!(&frame[ATTACH_HEAD_LEN..ATTACH_HEAD_LEN + 3], b"vol");
        for line in [
            format!("#define TAIRIX_ATTACH_HEAD_LEN {ATTACH_HEAD_LEN}u"),
            format!("#define TAIRIX_IMAGE_ATTACH_VERSION {IMAGE_ATTACH_VERSION}u"),
            format!("#define TAIRIX_IMAGE_NO_DIRECTORY {IMAGE_NO_DIRECTORY:#x}u"),
            format!("#define TAIRIX_IMAGE_ATTACH_MAX {IMAGE_ATTACH_MAX}u"),
            format!("#define TAIRIX_NETWORK_ATTACH_MAX {NETWORK_ATTACH_MAX}u"),
            format!("#define TAIRIX_VOLUME_NAME_MAX {VOLUME_NAME_MAX}u"),
        ] {
            assert_line(&h, &line);
        }
    }

    /// The presentations, the read-only flag, the network attach's version and
    /// every filesystem an image attach may expect are named by the values
    /// `lib/abi` encodes.
    #[test]
    fn syscall_header_names_every_attach_value() {
        use tairix_abi::imageattach::{ImageAccess, ImageAttach, IMAGE_ATTACH_MAX};
        use tairix_abi::netattach::{NetworkAttach, Presentation, NETWORK_ATTACH_MAX};
        use tairix_abi::volume::VolumeFsType;
        let h = body("tairix_syscall.h");
        let at = |field: &str| field_at(&h, "tairix_attach_head", field);
        let mut frame = [0; NETWORK_ATTACH_MAX];
        for (presentation, name) in [
            (Presentation::Private, "PRESENTATION_PRIVATE"),
            (Presentation::Shared, "PRESENTATION_SHARED"),
        ] {
            let attach = NetworkAttach {
                name: Some("share"),
                presentation,
                read_only: true,
                target: None,
            };
            attach.encode(&mut frame).expect("a frame in shape");
            assert_byte(&h, name, frame[at("presentation")]);
            assert_flag(&h, "ATTACH_FLAG_READ_ONLY", frame[at("flags")]);
            let version = u16::from_le_bytes([frame[at("version")], frame[at("version") + 1]]);
            assert_line(&h, &format!("#define TAIRIX_FSSERVE_VERSION {version}u"));
        }
        let mut frame = [0; IMAGE_ATTACH_MAX];
        let read_only = ImageAttach {
            name: None,
            presentation: Presentation::Private,
            access: ImageAccess::ReadOnly,
            target: None,
            expects: None,
            adopt: false,
            file_name: None,
        };
        read_only.encode(&mut frame).expect("a frame in shape");
        assert_flag(&h, "ATTACH_FLAG_READ_ONLY", frame[at("flags")]);
        for fs in VolumeFsType::ALL {
            let value = fs.as_u8();
            assert!(
                h.lines()
                    .any(|line| line.starts_with("#define TAIRIX_VOLUME_FS_")
                        && line.ends_with(&format!(" ((uint8_t){value}u)"))),
                "no TAIRIX_VOLUME_FS_* names {value}:\n{h}"
            );
        }
        assert_eq!(
            h.matches("#define TAIRIX_VOLUME_FS_").count(),
            VolumeFsType::ALL.len()
        );
    }

    /// The detach frame's length and every mode are the bytes `lib/abi`
    /// encodes, each mode named once.
    #[test]
    fn syscall_header_names_the_detach_frame_as_lib_abi_encodes_it() {
        use tairix_abi::volume::{
            DetachMode, VolumeDetachRequest, VOLUME_DETACH_LEN, VOLUME_ID_LEN, VOLUME_LEFT_IN_USE,
        };
        let h = body("tairix_syscall.h");
        assert_line(
            &h,
            &format!("#define TAIRIX_VOLUME_DETACH_LEN {VOLUME_DETACH_LEN}u"),
        );
        assert_line(
            &h,
            &format!("#define TAIRIX_VOLUME_LEFT_IN_USE {VOLUME_LEFT_IN_USE}u"),
        );
        let modes = [
            ("PLAIN", DetachMode::Plain),
            ("FORCE", DetachMode::Force),
            ("LOST", DetachMode::Lost),
            ("IDLE", DetachMode::Idle),
        ];
        for (name, mode) in modes {
            let mut frame = [0; VOLUME_DETACH_LEN];
            VolumeDetachRequest {
                volume_id: [9; VOLUME_ID_LEN],
                mode,
            }
            .encode(&mut frame)
            .expect("a frame in shape");
            assert_byte(&h, &format!("VOLUME_DETACH_{name}"), frame[VOLUME_ID_LEN]);
        }
        assert_eq!(
            h.matches("#define TAIRIX_VOLUME_DETACH_").count(),
            1 + modes.len(),
            "the length and every mode"
        );
    }

    /// Both attach replies are the replies `lib/abi` encodes, each field at
    /// the byte the encoder writes it at, and every outcome and refusal is
    /// named by its code, so a C caller reads the reply in place.
    #[test]
    fn syscall_header_lays_the_attach_replies_out_as_lib_abi_encodes_them() {
        use tairix_abi::imageattach::{ImageAttachReply, ImageRefusal};
        use tairix_abi::netattach::{
            AttachReply, NetworkAttachReply, ATTACH_OUTCOME_LEN, ATTACH_REPLY_LEN,
        };
        use tairix_abi::volume::{VOLUME_ID_LEN, VOLUME_NAME_MAX};
        let h = body("tairix_syscall.h");
        let mut volume_id = [0; VOLUME_ID_LEN];
        for (index, slot) in volume_id.iter_mut().enumerate() {
            *slot = u8::try_from(index).expect("small") + 0xA0;
        }
        let reply = AttachReply::new(volume_id, "vol", true).expect("a name the catalog takes");
        let wire = reply.encode();
        assert_eq!(
            c_field_offsets(&h, "tairix_attach_reply"),
            vec![
                ("volume_id".to_owned(), 0),
                ("name_len".to_owned(), VOLUME_ID_LEN),
                ("flags".to_owned(), VOLUME_ID_LEN + 1),
                ("name".to_owned(), VOLUME_ID_LEN + 8),
            ]
        );
        assert_eq!(wire[..VOLUME_ID_LEN], volume_id);
        assert_eq!(wire[VOLUME_ID_LEN], 3);
        assert_flag(&h, "ATTACH_REPLY_FLAG_READ_ONLY", wire[VOLUME_ID_LEN + 1]);
        assert_eq!(&wire[VOLUME_ID_LEN + 8..VOLUME_ID_LEN + 11], b"vol");
        assert_eq!(VOLUME_ID_LEN + 8 + VOLUME_NAME_MAX, ATTACH_REPLY_LEN);
        assert_line(
            &h,
            &format!("#define TAIRIX_ATTACH_REPLY_LEN {ATTACH_REPLY_LEN}u"),
        );
        assert_line(&h, &format!("    uint8_t volume_id[{VOLUME_ID_LEN}];"));
        assert_line(&h, &format!("    uint8_t name[{VOLUME_NAME_MAX}];"));

        assert_eq!(
            c_field_offsets_with(
                &h,
                "tairix_attach_outcome",
                &[("tairix_attach_reply_t", ATTACH_REPLY_LEN, 1)]
            ),
            vec![
                ("outcome".to_owned(), 0),
                ("refusal".to_owned(), 1),
                ("refused_errno".to_owned(), 4),
                ("volume".to_owned(), 8),
            ]
        );
        assert_eq!(8 + ATTACH_REPLY_LEN, ATTACH_OUTCOME_LEN);
        assert_line(
            &h,
            &format!("#define TAIRIX_ATTACH_OUTCOME_LEN {ATTACH_OUTCOME_LEN}u"),
        );
        for (wire, name) in [
            (
                ImageAttachReply::Attached(reply).encode(),
                "ATTACH_OUTCOME_ATTACHED",
            ),
            (
                NetworkAttachReply::Attached(reply).encode(),
                "ATTACH_OUTCOME_ATTACHED",
            ),
            (
                ImageAttachReply::AlreadyAttached(reply).encode(),
                "IMAGE_ATTACH_OUTCOME_ALREADY_ATTACHED",
            ),
        ] {
            assert_byte(&h, name, wire[0]);
            assert_eq!(wire[1], 0, "an attached volume carries no refusal");
            assert_eq!(wire[8..], reply.encode());
        }
        let mut refusals = 0;
        for raw in 0..=u8::MAX {
            let Ok(refusal) = ImageRefusal::from_u8(raw) else {
                continue;
            };
            refusals += 1;
            let wire = ImageAttachReply::Refused(refusal).encode();
            assert_byte(&h, "IMAGE_ATTACH_OUTCOME_REFUSED", wire[0]);
            assert_byte(
                &h,
                &format!("IMAGE_REFUSAL_{}", refusal.as_str().to_ascii_uppercase()),
                wire[1],
            );
            assert!(
                wire[8..].iter().all(|&b| b == 0),
                "a refusal names no volume"
            );
        }
        assert_eq!(refusals, ImageRefusal::ALL.len(), "every refusal decodes");
        assert_eq!(h.matches("#define TAIRIX_IMAGE_REFUSAL_").count(), refusals);
    }

    /// A refused target and a refused name are each named by the outcome
    /// `lib/abi` encodes for an image attach and a network attach alike, the
    /// errno where the encoder writes it, and nothing else.
    #[test]
    fn syscall_header_names_the_refused_target_and_name_outcomes() {
        use tairix_abi::imageattach::ImageAttachReply;
        use tairix_abi::netattach::NetworkAttachReply;
        let h = body("tairix_syscall.h");
        for (wire, outcome) in [
            (
                ImageAttachReply::TargetRefused(Errno::NotEmpty).encode(),
                "ATTACH_OUTCOME_TARGET_REFUSED",
            ),
            (
                NetworkAttachReply::TargetRefused(Errno::NotEmpty).encode(),
                "ATTACH_OUTCOME_TARGET_REFUSED",
            ),
            (
                ImageAttachReply::NameRefused(Errno::NotEmpty).encode(),
                "ATTACH_OUTCOME_NAME_REFUSED",
            ),
            (
                NetworkAttachReply::NameRefused(Errno::NotEmpty).encode(),
                "ATTACH_OUTCOME_NAME_REFUSED",
            ),
        ] {
            assert_byte(&h, outcome, wire[0]);
            assert_eq!(wire[4..8], Errno::NotEmpty.as_i32().to_le_bytes());
            assert!(
                wire[1..4].iter().chain(&wire[8..]).all(|&b| b == 0),
                "{outcome} names no refusal and no volume"
            );
        }
    }

    /// A mount record's class and an unowned record's owner word are named in
    /// the header by the values `lib/abi` encodes.
    #[test]
    fn sysinfo_header_names_the_volume_classes_and_the_unowned_word() {
        use tairix_abi::sysinfo::{VolumeClass, MOUNT_NO_OWNER};
        let h = body("tairix_sysinfo.h");
        for (class, name) in [
            (VolumeClass::Local, "LOCAL"),
            (VolumeClass::Network, "NETWORK"),
            (VolumeClass::Image, "IMAGE"),
        ] {
            let line = format!(
                "#define TAIRIX_VOLUME_CLASS_{name} ((uint8_t){}u)",
                class as u8
            );
            assert!(h.contains(&line), "missing `{line}` in:\n{h}");
        }
        let classes = (0..=u8::MAX)
            .filter(|&raw| VolumeClass::from_u8(raw).is_ok())
            .count();
        assert_eq!(h.matches("#define TAIRIX_VOLUME_CLASS_").count(), classes);
        assert!(
            h.contains(&format!(
                "#define TAIRIX_MOUNT_NO_OWNER {MOUNT_NO_OWNER:#x}u"
            )),
            "{h}"
        );
        assert!(
            !h.contains("0xFFFFFFFF"),
            "the sentinel is named, never re-typed:\n{h}"
        );
    }

    #[test]
    fn name_max_is_respected_by_every_prototype_symbol() {
        // The generator never truncates a name; this guards the assumption
        // that the source-of-truth names already fit SYSCALL_NAME_MAX.
        for spec in SYSCALLS {
            assert!(
                spec.name.len() <= SYSCALL_NAME_MAX,
                "syscall name too long: {}",
                spec.name
            );
        }
    }

    #[test]
    fn committed_headers_are_in_sync() {
        let root = workspace_root();
        let dir = root.join(DEFAULT_INCLUDE_DIR);
        check_sync(&root, &dir).expect("committed headers must match lib/abi");
    }

    #[test]
    fn missing_header_is_an_error() {
        let root = workspace_root();
        let absent = root.join("include").join("__nope__");
        let err = check_sync(&root, &absent).unwrap_err();
        assert!(err.contains("is missing"), "{err}");
    }

    #[test]
    fn stale_header_is_detected() {
        let root = workspace_root();
        // Write a deliberately wrong header set under the workspace scratch
        // area (target/tmp) so a failed test never leaks into /tmp.
        let tmp = root.join("target").join("tmp").join("xtask_c_header_stale");
        std::fs::create_dir_all(&tmp).expect("tmpdir");
        for header in generate_all() {
            std::fs::write(tmp.join(header.file_name), "/* not generated */\n").expect("write");
        }
        let err = check_sync(&root, &tmp).unwrap_err();
        assert!(err.contains("out of date"), "{err}");
    }
}
