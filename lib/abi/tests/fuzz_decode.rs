//! Deterministic fuzz-style integration test for the ABI decoders.
//!
//! Every decoder in `lib/abi` accepts an arbitrary byte slice from a
//! possibly hostile peer; the right way to drive it is
//! a fuzz harness. This file is the smoke harness that runs in
//! `cargo test`: the shared seeded `Prng` generates 100 000 short
//! pseudo-random inputs and asserts the decoders refuse them cleanly
//! without panicking and without ever producing an `Ok` result that
//! disagrees with the round-trip encoder.
//!
//! The same set of decoder functions is the entry point the `cargo xtask
//! fuzz` orchestrator drives for its wall-clock budget per PR; the helper [`exercise`] keeps the contract centralised so the two
//! cannot drift.
//!
//! ## Seed and budget
//!
//! Seed selection, the start-of-test seed log, and the smoke / soak loop are
//! the shared `tairix_fuzzseed` seam (one definition). A plain `cargo test`
//! runs the fixed [`SMOKE_ITERATIONS`] sweep **once** from a *fresh, logged*
//! seed; `cargo xtask fuzz --soak` sets `TAIRIX_FUZZ_BUDGET_SECS` and the
//! PRNG-driven harness keeps drawing inputs from the *same continuing* stream
//! until the deadline elapses. The seed is logged at the start of the run (and
//! pinnable via `--seed`/`TAIRIX_FUZZ_SEED`), so a fresh-seed crash is still
//! reproducible. The bit-flip harness is an exhaustive boundary sweep, not a
//! random one, so it does not draw a seed.

use tairix_abi::appdata_ipc::{
    decode_blob_list_reply, decode_document_reply, decode_grant_reply, decode_quota_reply,
    decode_temp_reply, encode_blob_list_reply, encode_document_reply, encode_grant_reply,
    encode_quota_reply, encode_temp_reply, AppDataRequest, BlobListing, ConfigDocument,
    APPDATA_BLOB_ENTRY_LEN, APPDATA_BLOB_LIST_MAX, APPDATA_DOCUMENT_MAX, APPDATA_GRANT_REPLY_LEN,
    APPDATA_MAX_REPLY, APPDATA_MAX_REQUEST, APPDATA_QUOTA_REPLY_LEN, APPDATA_TEMP_REPLY_LEN,
};
use tairix_abi::desktop::CURSOR_SET_NAME_MAX;
use tairix_abi::display_ipc::{
    decode_buffer_reply, decode_configure_reply, decode_lent_reply, decode_mode_reply,
    decode_planes_reply, decode_present_reply, decode_stats_reply, encode_buffer_reply,
    encode_configure_reply, encode_lent_reply, encode_mode_reply, encode_planes_reply,
    encode_present_reply, encode_stats_reply, BufferGrant, ConfiguredFrames, DisplayEvent,
    DisplayRequest, DisplayStats, GrantedBuffer, LayerList, LentFrame, LentFrames, Planes,
    PresentReply,
};
use tairix_abi::driver::clock::ClockRate;
use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, BufferId, CursorCaps, DamageList, DamageRect, DisplayDeviceReport,
    DisplayFormat, DisplayMode, DisplayPower, OutputMode, Presented, RefreshRate, LENT_FRAMES,
};
use tairix_abi::driver::net_channel::{
    decode_facts_reply, decode_service_reply, NetChannelNotify, NetChannelRequest,
};
use tairix_abi::elevate::{
    ElevateArgv, ElevateReply, ElevateRequest, ELEVATE_MAX_ARGS, ELEVATE_MAX_ARGV_BYTES,
    ELEVATE_MAX_OUTPUT, ELEVATE_MAX_REPLY, ELEVATE_MAX_REQUEST,
};
use tairix_abi::font_ipc::{
    decode_families_reply, decode_glyphs_reply, decode_metrics_reply, encode_families_reply,
    FamilyKey, FontRequest, GlyphBatchWriter, GlyphRun, FONT_MAX_FAMILIES_REPLY,
    FONT_MAX_GLYPH_REPLY, FONT_MAX_GLYPH_RUN,
};
use tairix_abi::fs::{
    DirChange, DirChangeBatch, DirEntries, DirEntry, FileKind, FileStat, NodeExpect, OpenFlags,
    PathAt, FS_PATH_MAX,
};
use tairix_abi::input::{KeyEdge, KeyInput, PointerButtonCode, PointerInput, TimedPointer};
use tairix_abi::net::{
    decode_bind_reply, decode_send_reply, decode_socket_reply, SocketDatagram, SocketDelivery,
    SocketRequest, SocketStreamEvent,
};
use tairix_abi::notice::{Notice, NoticeTopic, NOTICE_PAYLOAD_MAX};
use tairix_abi::notify_ipc::{NotifyBody, NotifyRequest, NotifySeverity, NotifyTitle};
use tairix_abi::pinboard_ipc::{
    decode_sound_reading, decode_sound_themes, encode_sound_reading, encode_sound_themes,
    PinboardDocument, PinboardRequest, SoundFile, SoundReading, PINBOARD_MAX_REPLY,
    PINBOARD_MAX_REQUEST,
};
use tairix_abi::power::PowerAction;
use tairix_abi::process::{
    FdWire, ProcessStart, ProcessStartHeader, SpawnAttach, SpawnLimits, SpawnSession, StringSlot,
    SPAWN_ATTACH_LEN, SPAWN_UID_INHERIT, STD_STREAM_COUNT,
};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::rlimit::ResourceLimit;
use tairix_abi::seat::SeatAdminRequest;
use tairix_abi::secret::Secret;
use tairix_abi::service_control::{
    decode_enrol_reply as decode_service_enrol_reply,
    decode_notice_reply as decode_service_notice_reply,
    decode_reply as decode_service_control_reply, ServiceControlRequest, ServiceEnrolRequest,
    REQUEST_LEN as SERVICE_CONTROL_REQUEST_LEN,
};
use tairix_abi::session_ipc::{
    decode_account_page, decode_zone_store_reply, encode_account_page, encode_zone_store_reply,
    SessionRequest, SessionVerdict, SESSION_MAX_REPLY, SESSION_MAX_REQUEST, SESSION_VERDICT_LEN,
    SESSION_ZONE_STORE_LEN,
};
use tairix_abi::settings_ipc::{
    decode_reply as decode_settings_reply, encode_read, encode_reply as encode_settings_reply,
    encode_set, Setting, SettingsRequest, DOCUMENT_MAX, MAX_SETTINGS, NAME_MAX, SETTINGS_REPLY_MAX,
    SETTINGS_REQUEST_MAX,
};
use tairix_abi::sound_cue::{
    decode_cue_reply, encode_cue_reply, names_policy, Answer, CueOutcome, CueRequest, Silence,
    SoundEvent, CUE_REQUEST_MAX,
};
use tairix_abi::switchboard_ipc::{
    decode_publish_reply, CommandSection, DeviceCapacity, FrameReport, MachineCommitted,
    MachineComposition, MachineCores, MachineCpu, MachineDevice, MachineDeviceName, MachineHistory,
    MachineHost, MachineInterface, MachineInterfaceName, MachineMemory, MachineNetwork,
    MachineReport, MachineScope, MachineStorage, MachineTask, MachineTasks, NetworkReport,
    Permille, ReportPeriod, SeatReport, SwitchboardCommand, SwitchboardRequest, TrayPressure,
    TrayPressureCount, TrayPressureKind, TraySummary, TrayTask, TrayTaskName,
};
use tairix_abi::sysinfo::{
    decode_reply, encode_reply_ok, fold_cache_ledgers, CacheLedgerRecord, CacheReportRequest,
    CpuLoadRecord, DesktopFrameRecord, DesktopFrameTotals, DmaGroupRecord, DmaNodeRecord,
    DmaUnitRecord, GroupDirectoryRecord, IntrospectDomain, KernelMemoryStats, MemoryPressureStats,
    MountRecord, NetInterfaceRatesRequest, PageRequest, PlatformCompatible, ProcessRecord,
    RamzipStats, ReclaimClassRecord, ResourceLimitRecord, SeatRecord, SelfAccountRecord,
    SysinfoRequestHeader, SystemIdentity, Uptime, UserDirectoryRecord, ViewBindingRecord,
    VolumeIoQueueRecord, VolumeIoStatsRecord, VolumeRemovalRecord, SYSINFO_REPLY_STATUS_LEN,
};
use tairix_abi::time::{Duration64, Time64};
use tairix_abi::touch::{
    Contact, ContactKind, TouchButtons, TouchExtent, TouchFrame, TouchSurface, TOUCH_CONTACTS_MAX,
};
use tairix_abi::users_admin::{
    decode_group_list, decode_user_list, UsersAdminRequest, USERS_ADMIN_MAX_REQUEST,
};
use tairix_abi::window_ipc::{
    decode_authorised_output_reply, encode_authorised_output_reply, AuthorisedOutcome,
    DocumentsRefusal, MenuAnchor, MenuOwner, SystemTask, WINDOW_AUTHORISED_OUTPUT_REPLY_MAX,
};
use tairix_abi::window_ipc::{
    decode_clipboard_reply, decode_connect_reply, decode_cursor_sets_reply,
    decode_drop_target_reply, decode_hand_over_reply, decode_handle_reply, decode_menu_text_reply,
    decode_notify_sources_reply, decode_offered_file_reply, decode_offered_items_reply,
    decode_open_target_reply, decode_path_reply, decode_picked_name_reply, decode_wallpapers_reply,
    encode_drop_target_reply, encode_offered_file_reply, encode_offered_items_reply,
    encode_open_target_reply, encode_path_reply, encode_picked_name_reply, AlertButton,
    AlertButtonRole, AlertOutcome, AlertSeverity, AlertSpec, AppBar, AppBarClick, AppMenu,
    AppMenuEntry, AppMenuEntryText, AppMenuItem, AppMenuItemId, AppMenuLabel, AppMenuMark,
    AppMenuReason, AppMenuRole, AppMenuRow, AppMenuShortcut, AppMenuSymbol, ApplicationName,
    BundleRunPath, ClipboardKind, CursorShape, DocumentName, DragAt, DragItems, DragOwnIcon,
    DragOwnSource, DragPicture, DropOperation, DropSite, HandOverApplication, HandOverDocument,
    HandOverTarget, IconAsset, IconPath, MenuOutcome, MenuRefusal, PaneName, PickPurpose,
    PreviewOutcome, PreviewSubject, SaveFormat, SaveFormats, ToolOver, TooltipText, WindowEvent,
    WindowRegion, WindowRequest, WindowSizing, WindowTitle,
};
use tairix_abi::window_ipc::{
    decode_riscos_applications_reply, decode_riscos_seen_reply, encode_riscos_applications_reply,
    encode_riscos_seen_reply, RegisteredApplication, RiscOsChoicesChange, RiscOsMachine,
    RiscOsMachineMode, RiscOsProfile, RISCOS_APPLICATIONS_MAX,
    WINDOW_RISCOS_APPLICATIONS_REPLY_MAX,
};
use tairix_abi::window_ipc::{LandingName, LandingOutcome, LandingStep, ViewFilter, WindowView};
use tairix_abi::BUNDLE_ID_MAX;
use tairix_abi::{
    AppInfoHeader, IpcMessageHeader, LoadImage, ManifestHeader, NeededLibrary, Origin, PortName,
    ReadyCondition, ServiceLimit, ServiceManifest, ServiceNotice, ServiceUnit,
    PUBLISHER_CERT_CONTEXT, PUBLISHER_ID_CONTEXT, SYSCALL_TABLE_HASH_LEN,
};

/// Fixed CFI tag fed to [`LoadImage::parse`] in the harness. A random input
/// is overwhelmingly unlikely to match it, so the loader fails closed long
/// before mapping anything; the point is that no input panics.
const FUZZ_CFI_TAG: [u8; SYSCALL_TABLE_HASH_LEN] = [0u8; SYSCALL_TABLE_HASH_LEN];

/// Hand `check` `frame` once with each of its bits flipped, restoring each
/// after: the sweep that walks a well-formed frame's accept/reject boundary,
/// which random bytes almost never reach.
fn each_bit_flipped(frame: &mut [u8], mut check: impl FnMut(&[u8])) {
    for byte in 0..frame.len() {
        for bit in 0..8u32 {
            frame[byte] ^= 1 << bit;
            check(frame);
            frame[byte] ^= 1 << bit;
        }
    }
}

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 100_000;

/// Drive the elevation-protocol decoders on `bytes` (one arm of
/// [`exercise`]): an accepted request/reply must round-trip through its
/// encoder; everything else must refuse cleanly, never panic.
fn exercise_elevate(bytes: &[u8]) {
    if let Ok(request) = ElevateRequest::decode(bytes) {
        let mut buf = [0u8; ELEVATE_MAX_REQUEST];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted request must succeed");
        let redecoded = ElevateRequest::decode(&buf[..len])
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(reply) = ElevateReply::decode(bytes) {
        let mut buf = [0u8; ELEVATE_MAX_REPLY];
        let len = reply
            .encode(&mut buf)
            .expect("round-trip encode of an accepted reply must succeed");
        let redecoded = ElevateReply::decode(&buf[..len])
            .expect("round-trip of an accepted reply must succeed");
        assert_eq!(reply, redecoded);
    }
}

/// Drive the `session-v1` graphical-login decoders on `bytes` (one arm of
/// [`exercise_desktop_children`]): the request, the account page, and the verdict each
/// round-trip through their encoder; everything else refuses cleanly.
fn exercise_session_ipc(bytes: &[u8]) {
    if let Ok(request) = SessionRequest::decode(bytes) {
        let mut buf = [0u8; SESSION_MAX_REQUEST];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted request must succeed");
        let redecoded = SessionRequest::decode(&buf[..len])
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(page) = decode_account_page(bytes) {
        let mut buf = [0u8; SESSION_MAX_REPLY];
        let len = encode_account_page(&mut buf, page.total(), page.offset(), page.accounts())
            .expect("round-trip encode of an accepted page must succeed");
        let redecoded =
            decode_account_page(&buf[..len]).expect("round-trip of an accepted page must succeed");
        assert_eq!(page, redecoded);
    }
    if let Ok(verdict) = SessionVerdict::decode(bytes) {
        let mut buf = [0u8; SESSION_VERDICT_LEN];
        let len = verdict
            .encode(&mut buf)
            .expect("round-trip encode of an accepted verdict must succeed");
        let redecoded = SessionVerdict::decode(&buf[..len])
            .expect("round-trip of an accepted verdict must succeed");
        assert_eq!(verdict, redecoded);
    }
    if let Ok(handle) = decode_zone_store_reply(bytes) {
        let mut buf = [0u8; SESSION_ZONE_STORE_LEN];
        let len = encode_zone_store_reply(handle, &mut buf)
            .expect("round-trip encode of an accepted zone-store reply must succeed");
        assert_eq!(&buf[..len], bytes, "a zone-store reply has one encoding");
    }
}

/// Drive the `users_admin` decoders on `bytes` (one arm of [`exercise`]):
/// the typed request record round-trips through its encoder, and walking
/// every list-response entry must refuse cleanly, never panic (a
/// malformed entry ends the iteration fail-closed).
fn exercise_users_admin(bytes: &[u8]) {
    if let Ok(request) = UsersAdminRequest::decode(bytes) {
        let mut buf = [0u8; USERS_ADMIN_MAX_REQUEST];
        let len = request
            .encode_into(&mut buf)
            .expect("round-trip encode of an accepted request must succeed");
        let redecoded = UsersAdminRequest::decode(&buf[..len])
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(entries) = decode_user_list(bytes) {
        for entry in entries {
            let _ = entry;
        }
    }
    if let Ok(entries) = decode_group_list(bytes) {
        for entry in entries {
            let _ = entry;
        }
    }
}

/// Drive the System Information record family on `bytes` (one arm of
/// [`exercise`]): each accepted request/record round-trips through its
/// encoder.
/// Every notice topic, so a payload that crosses the publish/read boundary is
/// fuzzed at its own exact length as well as at whatever length the corpus
/// happened to supply.
fn exercise_notice_payloads(bytes: &[u8]) {
    for topic in NoticeTopic::ALL {
        if let Ok(notice) = Notice::decode(topic, bytes) {
            let mut out = [0u8; NOTICE_PAYLOAD_MAX];
            let len = notice
                .encode(&mut out)
                .expect("an accepted payload must re-encode");
            assert_eq!(
                Notice::decode(topic, &out[..len]),
                Ok(notice),
                "round-trip of an accepted notice must succeed"
            );
        }
        if let Some(head) = bytes.get(..topic.payload_len()) {
            if let Ok(notice) = Notice::decode(topic, head) {
                assert_eq!(notice.topic(), topic);
            }
        }
    }
}

fn exercise_sysinfo_records(bytes: &[u8]) {
    if let Ok(req) = PageRequest::from_bytes(bytes) {
        let redecoded = PageRequest::from_bytes(&req.to_le_bytes())
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(req, redecoded);
    }
    if let Ok(req) = NetInterfaceRatesRequest::from_bytes(bytes) {
        let redecoded = NetInterfaceRatesRequest::from_bytes(&req.to_le_bytes())
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(req, redecoded);
    }
    if let Ok(rec) = MountRecord::from_bytes(bytes) {
        let redecoded = MountRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(rec) = ViewBindingRecord::from_bytes(bytes) {
        let redecoded = ViewBindingRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(rec) = VolumeRemovalRecord::from_bytes(bytes) {
        let encoded = rec.to_le_bytes();
        assert_eq!(
            &encoded[..],
            &bytes[..VolumeRemovalRecord::WIRE_LEN],
            "an accepted removal was normalised"
        );
    }
    if let Ok(board) = PlatformCompatible::decode(bytes) {
        let mut out = [0u8; PlatformCompatible::WIRE_MAX];
        let len = board
            .encode(&mut out)
            .expect("an accepted answer re-encodes");
        assert_eq!(&out[..len], bytes, "a board answer was normalised");
    }
    if let Ok(rec) = ProcessRecord::from_bytes(bytes) {
        let redecoded = ProcessRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(stats) = KernelMemoryStats::from_bytes(bytes) {
        let redecoded = KernelMemoryStats::from_bytes(&stats.to_le_bytes())
            .expect("round-trip of accepted stats must succeed");
        assert_eq!(stats, redecoded);
    }
    if let Ok(up) = Uptime::from_bytes(bytes) {
        let redecoded = Uptime::from_bytes(&up.to_le_bytes())
            .expect("round-trip of an accepted uptime must succeed");
        assert_eq!(up, redecoded);
    }
    if let Ok(id) = SystemIdentity::from_bytes(bytes) {
        let redecoded = SystemIdentity::from_bytes(&id.to_le_bytes())
            .expect("round-trip of an accepted identity must succeed");
        assert_eq!(id, redecoded);
    }
    if let Ok(rec) = SeatRecord::from_bytes(bytes) {
        let redecoded = SeatRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    exercise_sysinfo_directory_records(bytes);
    exercise_sysinfo_memory_records(bytes);
}

/// The account-directory half of the `sysinfo-v1` record sweep: the two
/// ungated directory frames and the caller's own account record.
fn exercise_sysinfo_directory_records(bytes: &[u8]) {
    if let Ok(rec) = UserDirectoryRecord::from_bytes(bytes) {
        let redecoded = UserDirectoryRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
        assert!(rec.name_bytes().len() <= usize::from(rec.name_len));
    }
    if let Ok(rec) = GroupDirectoryRecord::from_bytes(bytes) {
        let redecoded = GroupDirectoryRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
        assert!(rec.name_bytes().len() <= usize::from(rec.name_len));
    }
    if let Ok(rec) = SelfAccountRecord::from_bytes(bytes) {
        let redecoded = SelfAccountRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
        // Every borrowed field stays inside its own inline buffer, so a
        // hostile declared length can never read a neighbouring field.
        assert_eq!(rec.name_bytes().len(), usize::from(rec.name_len));
        assert_eq!(rec.display_name_bytes().len(), usize::from(rec.display_len));
        assert_eq!(rec.home_bytes().len(), usize::from(rec.home_len));
        assert_eq!(rec.shell_bytes().len(), usize::from(rec.shell_len));
        assert_eq!(rec.supplementary_gids().len(), usize::from(rec.gid_count));
    }
}

/// Every `sysinfo-v1` record family: the inventory, the memory accounting,
/// the per-device statistics, and the desktop frame counters.
fn exercise_sysinfo(bytes: &[u8]) {
    exercise_sysinfo_records(bytes);
    exercise_device_stat_records(bytes);
    exercise_desktop_frame_records(bytes);
    exercise_dma_translation_records(bytes);
}

/// The DMA-translation reads: the unit, group and node records.
fn exercise_dma_translation_records(bytes: &[u8]) {
    if let Ok(rec) = DmaUnitRecord::from_bytes(bytes) {
        let redecoded = DmaUnitRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(rec) = DmaGroupRecord::from_bytes(bytes) {
        let redecoded = DmaGroupRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(rec) = DmaNodeRecord::from_bytes(bytes) {
        let redecoded = DmaNodeRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
}

/// The memory-accounting half of the `sysinfo-v1` record sweep: the pressure
/// gauge, the reclaim classes, the cache ledgers, and the CPU load series.
fn exercise_sysinfo_memory_records(bytes: &[u8]) {
    if let Ok(stats) = MemoryPressureStats::from_bytes(bytes) {
        let redecoded = MemoryPressureStats::from_bytes(&stats.to_le_bytes())
            .expect("round-trip of accepted pressure stats must succeed");
        assert_eq!(stats, redecoded);
    }
    if let Ok(rec) = ReclaimClassRecord::from_bytes(bytes) {
        let redecoded = ReclaimClassRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(req) = CacheReportRequest::from_bytes(bytes) {
        let redecoded = CacheReportRequest::from_bytes(&req.to_le_bytes())
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(req, redecoded);
    }
    if let Ok(rec) = CacheLedgerRecord::from_bytes(bytes) {
        let redecoded = CacheLedgerRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
        // A row that decoded is a row the whole system will fold and
        // render, so the label must already be renderable and the fold
        // must survive it — an accepted record can never be a shape a
        // later stage has to defend against a second time.
        assert!(rec.label().is_ascii() && !rec.label().is_empty());
        let totals = fold_cache_ledgers(&[rec, rec]);
        let total = totals
            .get(usize::from(rec.class))
            .expect("an accepted record's class indexes the fold");
        assert_eq!(
            total.payload_bytes,
            rec.payload_bytes.saturating_mul(2),
            "the fold must saturate rather than wrap"
        );
    }
    if let Ok(stats) = RamzipStats::from_bytes(bytes) {
        let redecoded = RamzipStats::from_bytes(&stats.to_le_bytes())
            .expect("round-trip of accepted ramzip stats must succeed");
        assert_eq!(stats, redecoded);
    }
    if let Ok(rec) = CpuLoadRecord::from_bytes(bytes) {
        let redecoded = CpuLoadRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
}

/// The per-volume statistics decoders, split out so the sysinfo sweep above
/// stays inside one screen.
fn exercise_device_stat_records(bytes: &[u8]) {
    if let Ok(rec) = VolumeIoStatsRecord::from_bytes(bytes) {
        let redecoded = VolumeIoStatsRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
    if let Ok(rec) = VolumeIoQueueRecord::from_bytes(bytes) {
        let redecoded = VolumeIoQueueRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
    }
}

/// The desktop frame-accounting decoders, split out so the sysinfo sweep above
/// stays inside one screen.
fn exercise_desktop_frame_records(bytes: &[u8]) {
    if let Ok(totals) = DesktopFrameTotals::from_bytes(bytes) {
        let redecoded = DesktopFrameTotals::from_bytes(&totals.to_le_bytes())
            .expect("round-trip of accepted totals must succeed");
        assert_eq!(totals, redecoded);
        // Accepted totals are totals a reader will divide by: the bounds the
        // decoder enforced must still hold of the value it handed back, so a
        // consumer never has to defend against a shape twice.
        assert!(totals.frames > 0 || totals == DesktopFrameTotals::ZERO);
        assert!(totals.peak_damaged_px <= totals.damaged_px);
        assert!(totals.opaque_px <= totals.damaged_px);
    }
    if let Ok(rec) = DesktopFrameRecord::from_bytes(bytes) {
        let redecoded = DesktopFrameRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(rec, redecoded);
        assert_ne!(rec.reporter_pid, 0, "a served row always names a publisher");
    }
}

/// Drive the service unit-metadata decoder on `bytes` (one arm of
/// [`exercise`]): the manager parses this record out of a service's signed
/// bundle, so it must refuse a corrupt one cleanly, never panic. The record
/// has a canonical encoding — the reserved field, the connect-capability
/// field, and the linger span are all forced to zero unless their flag says
/// otherwise — so an accepted record re-encodes to exactly the accepted
/// bytes and decodes back to an equal view.
fn exercise_service_manifest(bytes: &[u8]) {
    if let Ok(manifest) = ServiceManifest::from_bytes(bytes) {
        let requires: Vec<ReadyCondition> = manifest.requires().collect();
        let provides: Vec<ReadyCondition> = manifest.provides().collect();
        let dependencies: Vec<&str> = manifest.dependencies().collect();
        let limits: Vec<ServiceLimit> = manifest.limits().collect();
        let unit = ServiceUnit {
            account: manifest.account(),
            readiness: manifest.readiness(),
            activation: manifest.activation(),
            restart: manifest.restart(),
            stop_grace: manifest.stop_grace(),
            connect_capability: manifest.connect_capability(),
            requires: &requires,
            provides: &provides,
            dependencies: &dependencies,
            limits: &limits,
            watchdog: manifest.watchdog(),
        };
        let mut buf = vec![0u8; unit.encoded_len().expect("an accepted record has a length")];
        let len = unit
            .encode(&mut buf)
            .expect("round-trip encode of an accepted record must succeed");
        let redecoded = ServiceManifest::from_bytes(&buf[..len])
            .expect("round-trip of an accepted record must succeed");
        assert_eq!(manifest, redecoded);
        // The encoding is canonical, so it reproduces the accepted bytes.
        assert_eq!(&buf[..len], bytes);
    }
}

/// Drive the service-manager control decoders on `bytes` (one arm of
/// [`exercise`]): an accepted control request round-trips through its
/// canonical encoder, and the reply decoder — untrusted manager output the
/// control tool parses — must refuse a corrupt frame cleanly, never panic.
///
/// The lifecycle-notice frame rides here too, and is the sharpest of the
/// set: its endpoint takes no send capability, so *any* process on the
/// machine can hand these bytes to PID 1.
fn exercise_service_control(bytes: &[u8]) {
    if let Ok(notice) = ServiceNotice::from_bytes(bytes) {
        let out = notice.to_le_bytes();
        assert_eq!(
            ServiceNotice::from_bytes(&out),
            Ok(notice),
            "round-trip of an accepted notice must succeed"
        );
        // The encoding is canonical, so it reproduces the accepted prefix.
        assert_eq!(&out[..], &bytes[..ServiceNotice::WIRE_LEN]);
    }
    if let Ok(request) = ServiceControlRequest::decode(bytes) {
        let mut buf = [0u8; SERVICE_CONTROL_REQUEST_LEN];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted control request must succeed");
        let redecoded = ServiceControlRequest::decode(&buf[..len])
            .expect("round-trip of an accepted control request must succeed");
        assert_eq!(request, redecoded);
        // The encoding is canonical, so it reproduces the accepted bytes.
        assert_eq!(&buf[..len], bytes);
    }
    if let Ok(request) = ServiceEnrolRequest::decode(bytes) {
        let mut buf = [0u8; SERVICE_CONTROL_REQUEST_LEN];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted enrolment request must succeed");
        let redecoded = ServiceEnrolRequest::decode(&buf[..len])
            .expect("round-trip of an accepted enrolment request must succeed");
        assert_eq!(request, redecoded);
        assert_eq!(&buf[..len], bytes);
    }
    let _ = decode_service_control_reply(bytes);
    let _ = decode_service_enrol_reply(bytes);
    let _ = decode_service_notice_reply(bytes);
}

/// Drive the datagram-socket ABI decoders on `bytes` (one arm of
/// [`exercise`]): an accepted socket request or delivered datagram must
/// round-trip through its encoder, and the two reply decoders — untrusted
/// service output a client parses — must refuse a corrupt frame cleanly,
/// never panic.
fn exercise_net_socket(bytes: &[u8]) {
    if let Ok(request) = SocketRequest::from_bytes(bytes) {
        let mut buf = vec![0u8; SocketRequest::MAX_WIRE_LEN];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted socket request must succeed");
        let redecoded = SocketRequest::from_bytes(&buf[..len])
            .expect("round-trip of an accepted socket request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(datagram) = SocketDatagram::parse(bytes) {
        let mut buf = vec![0u8; SocketDatagram::MAX_WIRE_LEN];
        let len = datagram
            .encode(&mut buf)
            .expect("round-trip encode of an accepted datagram must succeed");
        let reparsed = SocketDatagram::parse(&buf[..len])
            .expect("round-trip of an accepted datagram must succeed");
        assert_eq!(datagram, reparsed);
    }
    if let Ok(event) = SocketStreamEvent::parse(bytes) {
        let mut buf = vec![0u8; SocketStreamEvent::MAX_WIRE_LEN];
        let len = event
            .encode(&mut buf)
            .expect("round-trip encode of an accepted stream event must succeed");
        assert_eq!(
            &buf[..len],
            bytes,
            "an accepted stream event is the one encoding of itself"
        );
    }
    let _ = decode_socket_reply(bytes);
    let _ = decode_bind_reply(bytes);
    let _ = decode_send_reply(bytes);
}

/// Drive the `netshare-v1` decoders on `bytes` (one arm of [`exercise`]): the
/// request the network-share service decodes from any program, and the reply
/// a client decodes from the service. An accepted frame re-encodes to itself.
fn exercise_netshare(bytes: &[u8]) {
    use tairix_abi::netshare_ipc::{NetshareReply, NetshareRequest};
    if let Ok(request) = NetshareRequest::decode(bytes) {
        let mut buf = vec![0u8; bytes.len()];
        let len = request
            .encode(&mut buf)
            .expect("an accepted netshare request must re-encode");
        assert_eq!(&buf[..len], bytes, "an accepted request is canonical");
    }
    if let Ok(reply) = NetshareReply::decode(bytes) {
        let mut buf = vec![0u8; bytes.len()];
        let len = reply
            .encode(&mut buf)
            .expect("an accepted netshare reply must re-encode");
        assert_eq!(&buf[..len], bytes, "an accepted reply is canonical");
        match reply {
            NetshareReply::Shares(shares) => {
                assert_eq!(shares.shares.iter().count(), shares.shares.len());
            }
            NetshareReply::Mounts(mounts) => assert_eq!(mounts.iter().count(), mounts.len()),
            _ => {}
        }
    }
}

/// Drive the network-attachment decoders on `bytes` (one arm of
/// [`exercise`]): the offer a server makes and the grant it is answered,
/// the attach a principal asks and its reply, a view bind, and a server's
/// word on its offer. An accepted frame re-encodes to itself.
fn exercise_netattach(bytes: &[u8]) {
    use tairix_abi::fsserve::Lanes;
    use tairix_abi::netattach::{
        AttachReply, FsserveCtl, NetworkAttach, NetworkAttachReply, NetworkOffer, OfferGrant,
        NETWORK_ATTACH_MAX, NETWORK_OFFER_MAX,
    };
    use tairix_abi::volume::{ViewBindRequest, VIEW_BIND_MAX};
    if let Ok(reply) = NetworkAttachReply::decode(bytes) {
        assert_eq!(
            &reply.encode()[..],
            bytes,
            "an accepted outcome is canonical"
        );
    }
    if let Ok(offer) = NetworkOffer::decode(bytes) {
        let mut out = vec![0u8; NETWORK_OFFER_MAX];
        let len = offer
            .encode(&mut out)
            .expect("an accepted offer must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted offer is canonical");
        assert!(offer.lanes.window_len() <= tairix_abi::fsserve::FSSERVE_WINDOW_MAX);
    }
    for lanes in [Lanes::ONE, Lanes::new(4, 64 * 1024).expect("lanes")] {
        if let Ok(grant) = OfferGrant::decode(bytes, lanes) {
            assert_eq!(&grant.encode()[..], bytes, "an accepted grant is canonical");
        }
    }
    if let Ok(attach) = NetworkAttach::decode(bytes) {
        let mut out = vec![0u8; NETWORK_ATTACH_MAX];
        let len = attach
            .encode(&mut out)
            .expect("an accepted attach must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted attach is canonical");
    }
    if let Ok(reply) = AttachReply::decode(bytes) {
        assert_eq!(&reply.encode()[..], bytes, "an accepted reply is canonical");
        assert!(tairix_abi::volume::validate_volume_name(reply.name().as_bytes()).is_ok());
    }
    if let Ok(request) = ViewBindRequest::decode(bytes) {
        let mut out = vec![0u8; VIEW_BIND_MAX];
        let len = request
            .encode(&mut out)
            .expect("an accepted bind must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted bind is canonical");
    }
    if let Some(word) = bytes.first_chunk::<4>() {
        let _ = FsserveCtl::from_u32(u32::from_le_bytes(*word));
    }
}

/// Well-formed frames of every network-attachment decoder.
fn netattach_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::driver::filesystem::{NameMatching, NodeId, NodeIdentity};
    use tairix_abi::fsserve::{Lanes, ServeGrant, ServeOffer};
    use tairix_abi::netattach::{
        AttachReply, NetworkAttach, NetworkAttachReply, NetworkOffer, OfferGrant, OfferId,
        Presentation, NETWORK_ATTACH_MAX, NETWORK_OFFER_MAX,
    };
    use tairix_abi::volume::{FormatName, ViewBindRequest, VIEW_BIND_MAX};
    let lanes = Lanes::new(4, 64 * 1024).expect("lanes");
    let offer = NetworkOffer {
        serve: ServeOffer {
            root: NodeId::from_raw(1),
            name_matching: NameMatching::AsciiCaseInsensitive,
            node_identity: NodeIdentity::Stable,
            attrs: false,
            title: false,
            title_apart: false,
            write_refusal: None,
            format: FormatName::Smb3,
        },
        for_uid: 1000,
        for_process: tairix_abi::origin::ProcId::from_raw([7; 16]),
        key: *b"0123456789abcdef",
        lanes,
        source: "//nas/share",
        label: "Share",
    };
    let mut frames = std::vec::Vec::new();
    let mut out = vec![0u8; NETWORK_OFFER_MAX];
    let len = offer.encode(&mut out).expect("encodes");
    frames.push(out[..len].to_vec());
    let grant = OfferGrant {
        grant: ServeGrant {
            endpoint: 7,
            window: 0x7000_0000,
            window_len: u32::try_from(lanes.window_len()).expect("a length"),
        },
        offer: OfferId::new(3).expect("an id"),
    };
    frames.push(grant.encode().to_vec());
    for presentation in [
        Presentation::Private,
        Presentation::Shared,
        Presentation::Explicit {
            uid: 42,
            gid: 7,
            dir_mode: 0o750,
            file_mode: 0o640,
        },
    ] {
        let attach = NetworkAttach {
            name: Some("share"),
            presentation,
            read_only: true,
            target: Some("/Users/ann/Home/nas"),
        };
        let mut out = vec![0u8; NETWORK_ATTACH_MAX];
        let len = attach.encode(&mut out).expect("encodes");
        frames.push(out[..len].to_vec());
    }
    let volume = AttachReply::new([9; 16], "share-2", true).expect("a reply");
    frames.push(volume.encode().to_vec());
    frames.push(NetworkAttachReply::Attached(volume).encode().to_vec());
    frames.push(
        NetworkAttachReply::TargetRefused(tairix_abi::Errno::NotEmpty)
            .encode()
            .to_vec(),
    );
    let bind = ViewBindRequest {
        volume_id: [9; 16],
        subtree: "/sub",
        target: "/Users/ann/Home/nas",
        narrowing: tairix_abi::driver::filesystem::MountFlags::READ_ONLY,
    };
    let mut out = vec![0u8; VIEW_BIND_MAX];
    let len = bind.encode(&mut out).expect("encodes");
    frames.push(out[..len].to_vec());
    frames
}

/// Every network-attachment frame, each bit flipped in turn: it decodes to
/// its own encoding or is refused, never panics.
#[test]
fn netattach_frames_with_flipped_bits_round_trip_or_are_refused() {
    for mut frame in netattach_frames() {
        exercise_netattach(&frame);
        each_bit_flipped(&mut frame, exercise_netattach);
    }
}

/// Drive the image-attachment decoders on `bytes` (one arm of [`exercise`]):
/// the attach a principal asks of a disk-image file, and the kernel's reply.
/// An accepted frame re-encodes to itself.
fn exercise_imageattach(bytes: &[u8]) {
    use tairix_abi::imageattach::{ImageAttach, ImageAttachReply, IMAGE_ATTACH_MAX};
    if let Ok(attach) = ImageAttach::decode(bytes) {
        let mut out = vec![0u8; IMAGE_ATTACH_MAX];
        let len = attach
            .encode(&mut out)
            .expect("an accepted image attach must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted image attach is canonical");
    }
    if let Ok(reply) = ImageAttachReply::decode(bytes) {
        assert_eq!(&reply.encode()[..], bytes, "an accepted reply is canonical");
    }
}

/// Well-formed frames of every image-attachment decoder.
fn imageattach_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::imageattach::{
        ImageAccess, ImageAttach, ImageAttachReply, ImageRefusal, IMAGE_ATTACH_MAX,
    };
    use tairix_abi::netattach::{AttachReply, Presentation};
    use tairix_abi::volume::{VolumeFsType, VolumeFsTypes};
    let mut frames = std::vec::Vec::new();
    for (name, target, expects, access) in [
        (None, None, None, ImageAccess::WritableWherePossible),
        (
            Some("floppy"),
            Some("/Users/ann/Home/floppy"),
            VolumeFsTypes::of([VolumeFsType::Affs]),
            ImageAccess::ReadOnly,
        ),
        (
            Some("dvd"),
            None,
            VolumeFsTypes::of([VolumeFsType::Udf, VolumeFsType::Iso9660]),
            ImageAccess::WritableWherePossible,
        ),
        (Some("disk"), None, None, ImageAccess::Writable),
    ] {
        let attach = ImageAttach {
            name,
            presentation: Presentation::Private,
            access,
            target,
            expects,
            adopt: false,
            file_name: None,
        };
        let mut out = vec![0u8; IMAGE_ATTACH_MAX];
        let len = attach.encode(&mut out).expect("encodes");
        frames.push(out[..len].to_vec());
    }
    let volume = AttachReply::new([9; 16], "floppy", false).expect("a reply");
    for reply in [
        ImageAttachReply::Attached(volume),
        ImageAttachReply::AlreadyAttached(volume),
        ImageAttachReply::Refused(ImageRefusal::RecordsOwners),
        ImageAttachReply::TargetRefused(tairix_abi::Errno::NotEmpty),
        ImageAttachReply::NameRefused(tairix_abi::Errno::AlreadyExists),
    ] {
        frames.push(reply.encode().to_vec());
    }
    frames
}

/// Every image-attachment frame, each bit flipped in turn: it decodes to its
/// own encoding or is refused, never panics.
#[test]
fn imageattach_frames_with_flipped_bits_round_trip_or_are_refused() {
    for mut frame in imageattach_frames() {
        exercise_imageattach(&frame);
        each_bit_flipped(&mut frame, exercise_imageattach);
    }
}

/// One open-target reply of every kind, the drained queue and a refusal among
/// them.
fn open_target_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::window_ipc::{OpenTarget, WINDOW_OPEN_TARGET_REPLY_MAX};
    let targets = [
        Ok(None),
        Ok(Some(OpenTarget::Path(b"/Users/ada/Home"))),
        Ok(Some(OpenTarget::Image(b"/Users/ada/Home/wb.adf"))),
        Ok(Some(OpenTarget::Document {
            name: b"holiday.png",
            grant: 9,
            writable: true,
        })),
        Ok(Some(OpenTarget::Pane(b"files"))),
        Ok(Some(OpenTarget::Placed {
            window_id: 5,
            x: 40,
            y: 60,
            name: b"map.png",
            grant: 9,
        })),
        Err(tairix_abi::Errno::NotFound),
    ];
    targets
        .into_iter()
        .map(|target| {
            let mut frame = [0u8; WINDOW_OPEN_TARGET_REPLY_MAX];
            let len = encode_open_target_reply(&mut frame, target);
            frame[..len].to_vec()
        })
        .collect()
}

/// Every open-target reply, each bit flipped in turn: it decodes to its own
/// encoding or is refused, never panics.
#[test]
fn open_target_frames_with_flipped_bits_round_trip_or_are_refused() {
    for mut frame in open_target_frames() {
        exercise_window_ipc(&frame);
        each_bit_flipped(&mut frame, exercise_window_ipc);
    }
}

/// Drive every volume-frame decoder on `bytes` (one arm of [`exercise`]): an
/// accepted attach, detach, retitle or control request is its own encoding,
/// and an accepted description is too, short of a medium record this ABI does
/// not define, which reads as none.
fn exercise_volume_requests(bytes: &[u8]) {
    use tairix_abi::volume::{
        VolumeAttachRequest, VolumeCtl, VolumeDetachRequest, VolumeInfo, VolumeReplayRequest,
        VolumeRetitleRequest, VOLUME_ATTACH_MAX_LEN, VOLUME_DETACH_LEN, VOLUME_REPLAY_LEN,
        VOLUME_RETITLE_MAX_LEN,
    };
    if let Ok(attach) = VolumeAttachRequest::decode(bytes) {
        let mut out = [0u8; VOLUME_ATTACH_MAX_LEN];
        let len = attach
            .encode(&mut out)
            .expect("an accepted attach must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted attach is canonical");
    }
    if let Ok(detach) = VolumeDetachRequest::decode(bytes) {
        let mut out = [0u8; VOLUME_DETACH_LEN];
        let len = detach
            .encode(&mut out)
            .expect("an accepted detach must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted detach is canonical");
    }
    if let Ok(retitle) = VolumeRetitleRequest::decode(bytes) {
        let mut out = [0u8; VOLUME_RETITLE_MAX_LEN];
        let len = retitle
            .encode(&mut out)
            .expect("an accepted retitle must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted retitle is canonical");
    }
    if let Ok(replay) = VolumeReplayRequest::decode(bytes) {
        let mut out = [0u8; VOLUME_REPLAY_LEN];
        let len = replay
            .encode(&mut out)
            .expect("an accepted answer must re-encode");
        assert_eq!(&out[..len], bytes, "an accepted answer is canonical");
    }
    if let Ok(ctl) = VolumeCtl::decode(bytes) {
        assert_eq!(
            &ctl.encode()[..],
            bytes,
            "an accepted control request is canonical"
        );
    }
    if let Ok(info) = VolumeInfo::decode(bytes) {
        let out = info.encode();
        // The medium record, at 48, reads more spellings than it writes.
        let medium = 48..48 + tairix_abi::blkio::BLK_MEDIUM_LEN;
        assert_eq!(
            (&out[..medium.start], &out[medium.end..]),
            (&bytes[..medium.start], &bytes[medium.end..]),
            "an accepted description is canonical"
        );
        assert_eq!(VolumeInfo::decode(&out), Ok(info));
    }
}

/// Well-formed frames of every volume-frame decoder.
fn volume_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::driver::block::{DiscLayout, DiscardCapability};
    use tairix_abi::volume::{
        DetachMode, VolumeAttachRequest, VolumeCtl, VolumeDetachRequest, VolumeFsType, VolumeInfo,
        ARCHIVE_WORK_FILES, VOLUME_ATTACH_MAX_LEN, VOLUME_DETACH_LEN,
    };
    let mut frames = std::vec::Vec::new();
    let mut attach = [0u8; VOLUME_ATTACH_MAX_LEN];
    let len = VolumeAttachRequest {
        endpoint: 7,
        window: 9,
        first_lba: 2048,
        blocks: 1 << 20,
        fstype: VolumeFsType::Fat32,
        name: b"usb-stick_1",
    }
    .encode(&mut attach)
    .expect("an attach in shape");
    frames.push(attach[..len].to_vec());
    for mode in [
        DetachMode::Plain,
        DetachMode::Force,
        DetachMode::Lost,
        DetachMode::Idle,
    ] {
        let mut detach = [0u8; VOLUME_DETACH_LEN];
        VolumeDetachRequest {
            volume_id: [0x5A; 16],
            mode,
        }
        .encode(&mut detach)
        .expect("a detach in shape");
        frames.push(detach.to_vec());
    }
    for ctl in [
        VolumeCtl::Info,
        VolumeCtl::Flush,
        VolumeCtl::Discard { lba: 64, blocks: 8 },
        VolumeCtl::Copy {
            from: 0,
            from_offset: 4096,
            to: 2,
            to_offset: 77,
            len: 1 << 20,
        },
        VolumeCtl::Truncate { region: 1, len: 9 },
        VolumeCtl::Commit { len: 1 << 33 },
    ] {
        frames.push(ctl.encode().to_vec());
    }
    for (read_only, discard, disc_layout, work_files) in [
        (
            false,
            DiscardCapability::unsupported(),
            None,
            ARCHIVE_WORK_FILES,
        ),
        (
            true,
            DiscardCapability {
                supported: true,
                granularity_blocks: 8,
                max_blocks_per_request: 4096,
            },
            Some(DiscLayout {
                last_session_start: 1000,
                last_recorded: Some(5000),
            }),
            0,
        ),
    ] {
        let info = VolumeInfo {
            block_size: 2048,
            block_count: 1 << 18,
            read_only,
            discard,
            disc_layout,
            medium: None,
            byte_len: (2048 << 18) - 77,
            work_files,
            // A writable archive's frame carries the name it was attached by.
            archive_name: (work_files > 0)
                .then(|| tairix_abi::volume::ArchiveName::new(b"notes.tar.gz"))
                .flatten(),
        };
        frames.push(info.encode().to_vec());
    }
    frames
}

/// Every volume frame, each bit flipped in turn: it decodes to its own
/// encoding or is refused, never panics.
#[test]
fn volume_frames_with_flipped_bits_round_trip_or_are_refused() {
    for mut frame in volume_frames() {
        exercise_volume_requests(&frame);
        each_bit_flipped(&mut frame, exercise_volume_requests);
    }
}

/// Drive the link-local discovery decoders on `bytes` (one arm of
/// [`exercise`]): the call a client sends, the collect reply and doorbell a
/// client parses from the service, the grant store the service parses from
/// disk, a manifest's browsed types, and the link event the stack delivers.
/// An accepted frame must round-trip; a corrupt one must refuse cleanly.
fn exercise_discovery(bytes: &[u8]) {
    use tairix_abi::discovery_ipc::{
        decode_doorbell, decode_id_reply, CollectReply, CollectWriter, DiscoveryRequest, Entry,
        DISCOVERY_MAX_REPLY, DISCOVERY_MAX_REQUEST,
    };
    if let Ok(request) = DiscoveryRequest::decode(bytes) {
        let mut buf = [0u8; DISCOVERY_MAX_REQUEST];
        let len = request
            .encode(&mut buf)
            .expect("an accepted discovery request must re-encode");
        assert_eq!(&buf[..len], bytes, "an accepted request is canonical");
    }
    if let Ok(reply) = CollectReply::parse(bytes) {
        let mut buf = vec![0u8; DISCOVERY_MAX_REPLY.max(bytes.len())];
        let mut writer = CollectWriter::new(&mut buf).expect("room for a header");
        for entry in reply.entries() {
            writer
                .push(&entry)
                .expect("an accepted entry re-encodes into as much room");
        }
        let len = writer.finish(reply.more);
        assert_eq!(&buf[..len], bytes, "an accepted collect reply is canonical");
    }
    if let Ok(entry) = Entry::decode(bytes) {
        let mut buf = vec![0u8; entry.wire_len()];
        entry
            .encode(&mut buf)
            .expect("an accepted entry re-encodes");
        assert_eq!(buf, bytes);
    }
    let _ = decode_doorbell(bytes);
    let _ = decode_id_reply(bytes);
    let _ = tairix_abi::discovery_policy::read_grants(bytes, &mut |grant| {
        let mut line = [0u8; 256];
        let len = grant
            .write_line(&mut line)
            .expect("an accepted grant re-writes");
        let mut again = None;
        tairix_abi::discovery_policy::read_grants(&line[..len], &mut |read| {
            again = Some((read.publisher, read.service.name.len()));
            assert_eq!(read.bundle_id, grant.bundle_id);
            Ok(())
        })
        .expect("a written grant reads back");
        assert_eq!(again, Some((grant.publisher, grant.service.name.len())));
        Ok(())
    });
    if let Ok(SocketDelivery::Link(event)) = SocketDelivery::parse(bytes) {
        let encoded = event.encode().expect("an accepted link event re-encodes");
        assert_eq!(&encoded[..], bytes);
    }
}

/// Drive the cross-process NIC device-channel decoders on `bytes` (one arm
/// of [`exercise`]): an accepted control request or receive-notify must
/// round-trip through its encoder, and the two reply decoders — untrusted
/// driver output the stack parses — must refuse a corrupt frame cleanly,
/// never panic.
fn exercise_net_channel(bytes: &[u8]) {
    if let Ok(request) = NetChannelRequest::decode(bytes) {
        let mut buf = vec![0u8; NetChannelRequest::MAX_WIRE_LEN];
        let len = request
            .encode(&mut buf)
            .expect("round-trip encode of an accepted channel request must succeed");
        let redecoded = NetChannelRequest::decode(&buf[..len])
            .expect("round-trip of an accepted channel request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(notify) = NetChannelNotify::decode(bytes) {
        let redecoded = NetChannelNotify::decode(&notify.encode())
            .expect("round-trip of the notify frame must succeed");
        assert_eq!(notify, redecoded);
    }
    let _ = decode_facts_reply(bytes);
    let _ = decode_service_reply(bytes);
}

/// Drive the seat-manager protocol decoders on `bytes` (one arm of
/// [`exercise`]): an accepted seat-administration request must round-trip
/// through its encoder, and the shared status-reply decoder must refuse a
/// corrupt status word cleanly, never panic.
fn exercise_seatmgr(bytes: &[u8]) {
    if let Ok(request) = SeatAdminRequest::from_bytes(bytes) {
        let redecoded = SeatAdminRequest::from_bytes(&request.to_le_bytes())
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    let _ = decode_status_reply(bytes);
}

/// Drive the display-service protocol decoders on `bytes` (one arm of
/// [`exercise`]): an accepted display request must round-trip through its
/// encoder, and the output-reply decoder — untrusted service output a client
/// parses — must refuse a corrupt frame cleanly, never panic, and re-encode an
/// accepted one, an output or none, to an answer that decodes the same.
fn exercise_display_ipc(bytes: &[u8]) {
    if let Ok(request) = DisplayRequest::from_bytes(bytes) {
        let redecoded = DisplayRequest::from_bytes(&request.to_le_bytes())
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(output) = decode_mode_reply(bytes) {
        assert_eq!(
            decode_mode_reply(&encode_mode_reply(Ok(output))),
            Ok(output),
            "round-trip of an accepted output reply must succeed"
        );
    }
    let _ = decode_stats_reply(bytes);
    // The statistics record is also a packed `DISPLAY_DEVICE_STATS` record a
    // monitor decodes straight out of a paged reply, so it is driven as a
    // record in its own right and must round-trip once accepted.
    if let Ok(stats) = DisplayStats::from_bytes(bytes) {
        let redecoded = DisplayStats::from_bytes(&stats.to_le_bytes())
            .expect("round-trip of accepted statistics must succeed");
        assert_eq!(stats, redecoded);
    }
    // The replies and events a presenter parses are the driver's word, so an
    // accepted one must mean what it re-encodes to.
    if let Ok(frames) = decode_configure_reply(bytes) {
        assert_eq!(
            decode_configure_reply(&encode_configure_reply(Ok(frames))),
            Ok(frames)
        );
    }
    if let Ok(granted) = decode_buffer_reply(bytes) {
        assert_eq!(
            decode_buffer_reply(&encode_buffer_reply(Ok(granted))),
            Ok(granted)
        );
    }
    if let Ok(lent) = decode_lent_reply(bytes) {
        assert_eq!(decode_lent_reply(&encode_lent_reply(Ok(lent))), Ok(lent));
    }
    if let Ok(reply) = decode_present_reply(bytes) {
        assert_eq!(
            decode_present_reply(&encode_present_reply(Ok(reply))),
            Ok(reply)
        );
    }
    if let Ok(planes) = decode_planes_reply(bytes) {
        assert_eq!(
            decode_planes_reply(&encode_planes_reply(Ok(planes))),
            Ok(planes)
        );
    }
    if let Ok(event) = DisplayEvent::from_bytes(bytes) {
        assert_eq!(DisplayEvent::from_bytes(&event.to_le_bytes()), Ok(event));
    }
}

/// Drive the font-service protocol decoders on `bytes` (one arm of
/// [`exercise`]): an accepted font request must round-trip through its
/// encoder, and the glyph-batch, metrics, and family-list reply decoders
/// — untrusted service output a text-drawing client parses — must refuse a
/// corrupt frame cleanly, never panic. An accepted glyph batch or family
/// reply additionally round-trips through its encoder, exercising the
/// variable-length coverage and record framing.
fn exercise_font_ipc(bytes: &[u8]) {
    if let Ok(request) = FontRequest::from_bytes(bytes) {
        // A request is one fixed width with every unused field and run slot
        // zero, so an accepted frame is canonical: re-encoding it must
        // reproduce the very bytes that were accepted.
        let frame = request.to_le_bytes();
        assert_eq!(&frame[..], &bytes[..FontRequest::WIRE_LEN]);
        let redecoded = FontRequest::from_bytes(&frame)
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(batch) = decode_glyphs_reply(bytes) {
        let mut buf = vec![0u8; FONT_MAX_GLYPH_REPLY];
        let mut writer = GlyphBatchWriter::new(&mut buf)
            .expect("the protocol's own maximum frame holds a batch header");
        for glyph in batch.glyphs() {
            assert_eq!(
                writer.push(glyph),
                Ok(true),
                "every record of an accepted batch must fit the maximum frame again"
            );
        }
        let len = writer
            .finish()
            .expect("an accepted batch answers at least one glyph");
        let redecoded = decode_glyphs_reply(&buf[..len])
            .expect("round-trip of an accepted glyph batch must succeed");
        assert_eq!(batch, redecoded);
    }
    // A client builds a run from text it was handed, so the run's own length
    // bound is reachable without a decode.
    let scalars: Vec<char> = core::str::from_utf8(bytes)
        .unwrap_or_default()
        .chars()
        .take(FONT_MAX_GLYPH_RUN)
        .collect();
    if let Ok(run) = GlyphRun::new(&scalars) {
        assert_eq!(run.scalars(), &scalars[..]);
    }
    if let Ok(list) = decode_families_reply(bytes) {
        let mut buf = vec![0u8; FONT_MAX_FAMILIES_REPLY];
        let len = encode_families_reply(&mut buf, Ok(list.entries()))
            .expect("round-trip encode of an accepted family list must succeed");
        let redecoded = decode_families_reply(&buf[..len])
            .expect("round-trip of an accepted family list must succeed");
        assert_eq!(list, redecoded);
    }
    // A family key is built from bytes a client may take from a stored
    // preference, so its spelling check is attacker-reachable on its own.
    if bytes.len() >= 16 {
        let mut key = [0u8; 16];
        key.copy_from_slice(&bytes[..16]);
        if let Ok(key) = FamilyKey::from_wire(key) {
            assert_eq!(FamilyKey::from_wire(key.to_wire()), Ok(key));
            assert!(!key.as_str().is_empty());
        }
    }
    let _ = decode_metrics_reply(bytes);
}

/// Drive the window-channel protocol decoders on `bytes` (one arm of
/// [`exercise`]): an accepted window request or event must round-trip
/// through its encoder, and the reply decoders — untrusted session output
/// an app parses — must refuse a corrupt frame cleanly, never panic.
fn exercise_window_ipc(bytes: &[u8]) {
    if let Ok(request) = WindowRequest::from_bytes(bytes) {
        // An accepted request is exactly as long as its own operation, so
        // re-encoding it must reproduce the very bytes that were accepted.
        let mut frame = [0u8; WindowRequest::MAX_WIRE_LEN];
        let len = request
            .encode(&mut frame)
            .expect("the max frame holds any request");
        assert_eq!(&frame[..len], bytes);
        let redecoded = WindowRequest::from_bytes(&frame[..len])
            .expect("round-trip of an accepted request must succeed");
        assert_eq!(request, redecoded);
    }
    if let Ok(event) = WindowEvent::from_bytes(bytes) {
        let redecoded = WindowEvent::from_bytes(&event.to_le_bytes())
            .expect("round-trip of an accepted event must succeed");
        assert_eq!(event, redecoded);
    }
    let _ = decode_connect_reply(bytes);
    let _ = decode_handle_reply(bytes);
    if let Ok(held) = decode_clipboard_reply(bytes) {
        // Whatever a reply claims, it never claims more than the clipboard
        // may hold.
        assert!(usize::try_from(held.len)
            .is_ok_and(|len| len <= tairix_abi::window_ipc::CLIPBOARD_MAX_BYTES));
    }
    // An accepted open target re-encodes to the frame it was read from.
    if let Ok(target) = decode_open_target_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_OPEN_TARGET_REPLY_MAX];
        let len = encode_open_target_reply(&mut frame, Ok(target));
        assert_eq!(Some(&frame[..len]), bytes.get(..len));
    }
    if let Ok(target) = decode_drop_target_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_DROP_TARGET_REPLY_MAX];
        let len = encode_drop_target_reply(&mut frame, Ok(&target));
        assert_eq!(&frame[..len], bytes);
    }
    // So does a drag spot.
    if let Ok(folder) = decode_path_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_PATH_REPLY_MAX];
        let len = encode_path_reply(&mut frame, Ok(folder));
        assert_eq!(&frame[..len], bytes);
    }
    // And the media type of a file another application drags.
    if let Ok(media) = decode_offered_file_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_OFFERED_FILE_REPLY_MAX];
        let len = encode_offered_file_reply(&mut frame, Ok(media));
        assert_eq!(&frame[..len], bytes);
    }
    // And a page of the items a drag off the desktop carries.
    if let Ok(page) = decode_offered_items_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_OFFERED_ITEMS_REPLY_MAX];
        let len = encode_offered_items_reply(&mut frame, Ok((page.total(), page.iter())));
        assert_eq!(&frame[..len], bytes);
    }
    // A picked name re-encodes to exactly the frame it was read from.
    if let Ok(name) = decode_picked_name_reply(bytes) {
        let mut frame = [0u8; tairix_abi::window_ipc::WINDOW_PICKED_NAME_REPLY_MAX];
        let len = encode_picked_name_reply(&mut frame, Ok(&name));
        assert_eq!(&frame[..len], bytes);
    }
    let _ = decode_menu_text_reply(bytes);
    // A captured output re-encodes to exactly the frame it was read from.
    if let Ok(output) = decode_authorised_output_reply(bytes) {
        let mut frame = [0u8; WINDOW_AUTHORISED_OUTPUT_REPLY_MAX];
        let len = encode_authorised_output_reply(&mut frame, Ok(output));
        assert_eq!(&frame[..len], bytes);
    }
    let _ = decode_hand_over_reply(bytes);
    // The registry's answers re-encode to exactly the frame they were read
    // from, so neither admits a byte it would not write.
    let mut slots = [RegisteredApplication::BLANK; RISCOS_APPLICATIONS_MAX];
    if let Ok(applications) = decode_riscos_applications_reply(bytes, &mut slots) {
        let mut frame = [0u8; WINDOW_RISCOS_APPLICATIONS_REPLY_MAX];
        let len = encode_riscos_applications_reply(&mut frame, Ok(applications));
        assert_eq!(&frame[..len], bytes);
    }
    if let Ok(entry) = decode_riscos_seen_reply(bytes) {
        let frame = encode_riscos_seen_reply(Ok(entry));
        assert_eq!(&frame[..], bytes);
    }
    // A catalog page walks a length-prefixed body, so a frame lying about
    // its own entries must refuse rather than read past it.
    if let Ok(page) = decode_wallpapers_reply(bytes) {
        assert_eq!(page.entries().count(), page.len());
    }
    // So does a name list, and every name it admits is inside its bound.
    if let Ok(list) = decode_cursor_sets_reply(bytes) {
        assert_eq!(list.names().count(), list.len());
        assert!(list
            .names()
            .all(|name| !name.is_empty() && name.len() <= CURSOR_SET_NAME_MAX));
    }
    if let Ok(list) = decode_notify_sources_reply(bytes) {
        assert_eq!(list.names().count(), list.len());
        assert!(list
            .names()
            .all(|name| !name.is_empty() && name.len() <= BUNDLE_ID_MAX));
    }
}

/// Drive the notification-channel decoder on `bytes` (one arm of
/// [`exercise`]): an accepted notify request must round-trip through its
/// encoder; a corrupt frame must refuse cleanly, never panic.
fn exercise_notify_ipc(bytes: &[u8]) {
    if let Ok(request) = NotifyRequest::from_bytes(bytes) {
        let redecoded = NotifyRequest::from_bytes(&request.to_le_bytes())
            .expect("round-trip of an accepted notify request must succeed");
        assert_eq!(request, redecoded);
    }
}

/// Drive both directions of the cue protocol on `bytes` (one arm of
/// [`exercise`]): an accepted request or answer must round-trip through its
/// encoder; a corrupt frame must refuse cleanly, never panic.
fn exercise_sound_cue(bytes: &[u8]) {
    if let Ok(request) = CueRequest::from_bytes(bytes) {
        let mut frame = [0u8; CUE_REQUEST_MAX];
        let len = request
            .encode(&mut frame)
            .expect("an accepted cue request re-encodes");
        assert_eq!(&frame[..len], bytes, "a request has one spelling");
        assert_eq!(
            names_policy(bytes),
            matches!(request, CueRequest::Policy { .. }),
            "a request names the operation it decodes as"
        );
    }
    let answer = decode_cue_reply(bytes);
    assert_eq!(decode_cue_reply(&encode_cue_reply(answer)), answer);
}

/// Drive the settings protocol's decoders on `bytes` (one arm of
/// [`exercise`]): an accepted request holds only what the module admits and
/// re-encodes to exactly the bytes accepted, as does an accepted read reply.
fn exercise_settings_ipc(bytes: &[u8]) {
    match SettingsRequest::decode(bytes) {
        Ok(SettingsRequest::Read { document }) => {
            let mut frame = [0u8; 16];
            let len = encode_read(document, &mut frame).expect("an accepted read re-encodes");
            assert_eq!(&frame[..len], bytes, "a read has one spelling");
        }
        Ok(SettingsRequest::Set { document, settings }) => {
            let settings: std::vec::Vec<Setting<'_>> = settings.iter().collect();
            assert!(!settings.is_empty() && settings.len() <= MAX_SETTINGS);
            let (mut values, mut expected) = (0, 0);
            for setting in &settings {
                let (name, value) = (setting.name, setting.value);
                let held = setting.expected.unwrap_or_default();
                assert!(!name.is_empty() && name.len() <= NAME_MAX, "{name:?}");
                assert!(
                    !name
                        .chars()
                        .chain(value.chars())
                        .chain(held.chars())
                        .any(char::is_control),
                    "{setting:?}"
                );
                values += value.len();
                expected += held.len();
            }
            assert!(values <= DOCUMENT_MAX && expected <= DOCUMENT_MAX);
            let mut frame = std::vec![0u8; SETTINGS_REQUEST_MAX];
            let len =
                encode_set(document, &settings, &mut frame).expect("an accepted change re-encodes");
            assert_eq!(&frame[..len], bytes, "a change has one spelling");
        }
        Err(_) => {}
    }
    let answer = decode_settings_reply(bytes);
    if let Ok(document) = answer {
        let mut frame = std::vec![0u8; SETTINGS_REPLY_MAX];
        let len =
            encode_settings_reply(Ok(document), &mut frame).expect("an accepted reply re-encodes");
        assert_eq!(&frame[..len], bytes, "a reply has one spelling");
    }
}

/// Drive the pinboard channel's decoders on `bytes` (one arm of
/// [`exercise`]): an accepted request, sound reading or theme page must
/// re-encode to exactly the bytes accepted; a corrupt frame must refuse
/// cleanly, never panic.
fn exercise_pinboard_ipc(bytes: &[u8]) {
    if let Ok(request) = PinboardRequest::from_bytes(bytes) {
        let mut frame = [0u8; PINBOARD_MAX_REQUEST];
        let len = request
            .encode(&mut frame)
            .expect("an accepted pinboard request re-encodes");
        assert_eq!(&frame[..len], bytes, "a request has one spelling");
    }
    let mut frame = [0u8; PINBOARD_MAX_REPLY];
    match decode_sound_reading(bytes) {
        Ok(reading) => {
            let len = encode_sound_reading(Ok(&reading), &mut frame)
                .expect("an accepted reading re-encodes");
            assert_eq!(&frame[..len], bytes, "a reading has one spelling");
        }
        Err(err) => {
            let len = encode_sound_reading(Err(err), &mut frame).expect("a refusal encodes");
            assert_eq!(decode_sound_reading(&frame[..len]), Err(err));
        }
    }
    if let Ok(page) = decode_sound_themes(bytes) {
        let names: Vec<&str> = page.names().collect();
        assert_eq!(names.len(), page.len(), "every record was validated");
        let len = encode_sound_themes(&names, &mut frame).expect("an accepted page re-encodes");
        assert_eq!(&frame[..len], bytes, "a page has one spelling");
    }
}

/// Drive both directions of the Switchboard channel on `bytes` (one arm of
/// [`exercise`]): an accepted request or command must round-trip through its
/// encoder; a corrupt frame must refuse cleanly, never panic.
fn exercise_switchboard_ipc(bytes: &[u8]) {
    if let Ok(request) = SwitchboardRequest::from_bytes(bytes) {
        let redecoded = SwitchboardRequest::from_bytes(&request.to_le_bytes())
            .expect("round-trip of an accepted switchboard request must succeed");
        assert_eq!(request, redecoded);
    }
    // The reverse direction is attacker-reachable too: any process may send
    // a Switchboard instance's mailbox a frame, and the monitor decodes it
    // before it can check who sent it.
    if let Ok(command) = SwitchboardCommand::from_bytes(bytes) {
        let redecoded = SwitchboardCommand::from_bytes(&command.to_le_bytes())
            .expect("round-trip of an accepted switchboard command must succeed");
        assert_eq!(command, redecoded);
    }
    // The publish reply carries the session identity the monitor authenticates
    // every later command against, so a malformed reply must refuse rather
    // than yield an identity.
    let _ = decode_publish_reply(bytes);
    // The machine report is drawn over the lock, so a frame the session
    // accepts must be exactly the canonical encoding of what it decoded.
    if let Ok(report) = MachineReport::from_bytes(bytes) {
        let encoded = report.to_le_bytes();
        assert_eq!(
            bytes.get(..MachineReport::WIRE_LEN),
            Some(&encoded[..]),
            "an accepted machine report must be its own canonical encoding"
        );
    }
    // The network report reaches the icon bar from a process the session
    // spawned but did not write, so an accepted frame must likewise be its own
    // canonical encoding: nothing is normalised on the way in.
    if let Ok(report) = NetworkReport::from_bytes(bytes) {
        assert_eq!(
            bytes.get(..NetworkReport::WIRE_LEN),
            Some(&report.to_le_bytes()[..]),
            "an accepted network report must be its own canonical encoding"
        );
    }
}

/// Drive the screensaver protocol on `bytes` (one arm of
/// [`exercise_desktop_children`]).
///
/// Every saver is untrusted code, a user's own included, so the host decodes
/// whatever it sends; and a saver decodes its host's messages. An accepted
/// message must re-encode to the bytes it came from: nothing is normalised on
/// the way in.
fn exercise_saver_ipc(bytes: &[u8]) {
    use tairix_abi::saver_ipc::{HostMessage, SaverMessage, SAVER_HOST_MESSAGE_MAX};
    if let Ok(message) = SaverMessage::decode(bytes) {
        let mut out = [0u8; tairix_abi::saver_ipc::SAVER_MESSAGE_MAX];
        let len = message
            .encode(&mut out)
            .expect("an accepted saver message re-encodes");
        assert_eq!(&out[..len], bytes, "a saver message is its own encoding");
    }
    if let Ok(message) = HostMessage::decode(bytes) {
        let mut out = vec![0u8; SAVER_HOST_MESSAGE_MAX];
        let len = message
            .encode(&mut out)
            .expect("an accepted host message re-encodes");
        assert_eq!(&out[..len], bytes, "a host message is its own encoding");
    }
}

/// Drive what the desktop session decodes of the programs it starts — a
/// session's own, a screensaver's and its options, and the recorder's — on
/// `bytes` (one arm of [`exercise`]).
fn exercise_desktop_children(bytes: &[u8]) {
    exercise_session_ipc(bytes);
    exercise_saver_ipc(bytes);
    exercise_recorder_ipc(bytes);
    exercise_saver_options(bytes);
}

/// Drive the recorder protocol's two decoders on `bytes` (one arm of
/// [`exercise_desktop_children`]): the session decodes what the recorder it started says, and
/// the recorder what the session says. An accepted message must re-encode to
/// the bytes it came from.
fn exercise_recorder_ipc(bytes: &[u8]) {
    use tairix_abi::recorder_ipc::{
        RecorderMessage, SessionMessage, RECORDER_MESSAGE_MAX, RECORDER_SESSION_MESSAGE_MAX,
    };
    if let Ok(message) = RecorderMessage::decode(bytes) {
        let mut out = [0u8; RECORDER_MESSAGE_MAX];
        let len = message
            .encode(&mut out)
            .expect("an accepted recorder message re-encodes");
        assert_eq!(&out[..len], bytes, "a recorder message is its own encoding");
    }
    if let Ok(message) = SessionMessage::decode(bytes) {
        let mut out = vec![0u8; RECORDER_SESSION_MESSAGE_MAX];
        let len = message
            .encode(&mut out)
            .expect("an accepted session message re-encodes");
        assert_eq!(&out[..len], bytes, "a session message is its own encoding");
    }
}

/// Drive a manifest's browsed and published service-type tables on `bytes`
/// (one arm of [`exercise`]): a third-party bundle authors its own, so every
/// entry an accepted header names must decode or refuse, and one that
/// decodes must be exactly the entry its type encodes to.
fn exercise_service_types(bytes: &[u8]) {
    use tairix_abi::appinfo::{service_type_entry, SERVICE_TYPE_ENTRY_LEN};
    let Ok(header) = AppInfoHeader::from_bytes(bytes) else {
        return;
    };
    let body = bytes.get(AppInfoHeader::WIRE_LEN..).unwrap_or(&[]);
    let tables: [(usize, &dyn Fn(usize) -> Result<_, _>); 2] = [
        (usize::from(header.browse_count), &|index| {
            tairix_abi::browse_type_at(body, &header, index)
        }),
        (usize::from(header.publish_count), &|index| {
            tairix_abi::publish_type_at(body, &header, index)
        }),
    ];
    for (count, entry_at) in tables {
        for index in 0..=count {
            let Ok(service) = entry_at(index) else {
                continue;
            };
            assert!(index < count, "no entry past the count");
            let entry = service_type_entry(&service).expect("a decoded type re-encodes");
            let at = service.name.as_ptr().addr() - body.as_ptr().addr() - 2;
            assert_eq!(
                &body[at..at + SERVICE_TYPE_ENTRY_LEN],
                entry,
                "an entry is its type's own encoding"
            );
        }
    }
}

/// Drive a screensaver manifest's declared options on `bytes` (one arm of
/// [`exercise_desktop_children`]): a user's own saver is a self-signed manifest the desktop
/// reads to list it and the load gate reads to admit it, so every option an
/// accepted header names must decode or refuse, and one that decodes must
/// round-trip through its entry.
fn exercise_saver_options(bytes: &[u8]) {
    use tairix_abi::saver::{SaverOption, SAVER_OPTION_ENTRY_LEN};
    if let Some(entry) = bytes.get(..SAVER_OPTION_ENTRY_LEN) {
        if let Ok(option) = SaverOption::from_entry(entry) {
            assert_eq!(&option.to_entry()[..], entry, "an option is its own entry");
        }
    }
    let Ok(header) = AppInfoHeader::from_bytes(bytes) else {
        return;
    };
    let body = bytes.get(AppInfoHeader::WIRE_LEN..).unwrap_or(&[]);
    let all = tairix_abi::validate_saver_options(body, &header);
    for index in 0..=usize::from(header.option_count) {
        match tairix_abi::saver_option_at(body, &header, index) {
            Ok(option) => {
                let again = SaverOption::from_entry(&option.to_entry());
                assert_eq!(again, Ok(option));
            }
            Err(_) => assert!(
                index == usize::from(header.option_count) || all.is_err(),
                "a refused option fails the whole set"
            ),
        }
    }
}

/// Drive the app-data channel on `bytes` (one arm of [`exercise`]).
///
/// Every application on the machine may post to this endpoint, so the request
/// decoder is reachable by any process; and a caller decodes the daemon's own
/// replies, so both directions are attacker-reachable from one side or the
/// other. An accepted frame must round-trip; a corrupt one must refuse
/// cleanly, never panic.
fn exercise_appdata_ipc(bytes: &[u8]) {
    if let Ok(request) = AppDataRequest::decode(bytes) {
        let mut buf = [0u8; APPDATA_MAX_REQUEST];
        let len = request
            .encode(&mut buf)
            .expect("an accepted request must re-encode");
        let redecoded = AppDataRequest::decode(&buf[..len])
            .expect("round-trip of an accepted app-data request must succeed");
        assert_eq!(request, redecoded);
    }
    // The document reply is the other attacker-reachable direction: a client
    // decodes whatever the endpoint answered before it can trust any of it.
    // A whole document must round-trip; a capacity refusal must stay one.
    match decode_document_reply(bytes) {
        Ok(ConfigDocument::Whole(document)) => {
            // A buffer of exactly the document's own length is the smallest
            // capacity that must still deliver it whole.
            let capacity = u32::try_from(document.len()).expect("bounded by the document max");
            // Heap, not stack: a whole-document reply is 64 KiB wide.
            let mut buf = vec![0u8; APPDATA_MAX_REPLY];
            let len = encode_document_reply(document, capacity, &mut buf)
                .expect("an accepted document must re-encode");
            assert_eq!(
                decode_document_reply(&buf[..len]),
                Ok(ConfigDocument::Whole(document)),
                "round-trip of an accepted document reply must succeed"
            );
            // …and one byte short of it must refuse with the length to retry
            // at, never a truncated body.
            if !document.is_empty() {
                let len = encode_document_reply(document, capacity - 1, &mut buf)
                    .expect("a capacity refusal must encode");
                assert_eq!(
                    decode_document_reply(&buf[..len]),
                    Ok(ConfigDocument::NeedsCapacity(document.len()))
                );
            }
        }
        Ok(ConfigDocument::NeedsCapacity(needed)) => {
            assert!(needed > 0 && needed <= APPDATA_DOCUMENT_MAX);
        }
        Err(_) => {}
    }
    // The blob replies are the same two directions again: a caller decodes a
    // grant handle, a listing, and a quota before it can act on any of them,
    // and every one of the three is a frame a hostile or damaged service could
    // have produced.
    if let Ok(handle) = decode_grant_reply(bytes) {
        assert_ne!(handle, 0, "a decoded grant handle is never the invalid one");
        let mut buf = [0u8; APPDATA_GRANT_REPLY_LEN];
        let len = encode_grant_reply(handle, &mut buf).expect("an accepted handle must re-encode");
        assert_eq!(decode_grant_reply(&buf[..len]), Ok(handle));
    }
    match decode_blob_list_reply(bytes) {
        Ok(BlobListing::Whole(listing)) => {
            assert!(listing.len().is_multiple_of(APPDATA_BLOB_ENTRY_LEN));
            // Walking a whole listing must terminate and yield no more entries
            // than the body can hold, whatever the entries themselves say.
            assert!(
                decode_blob_list_reply(bytes)
                    .expect("just decoded")
                    .entries()
                    .count()
                    <= listing.len() / APPDATA_BLOB_ENTRY_LEN
            );
            let capacity = u32::try_from(listing.len()).expect("bounded by the listing max");
            let mut buf = vec![0u8; APPDATA_MAX_REPLY];
            let len = encode_blob_list_reply(listing, capacity, &mut buf)
                .expect("an accepted listing must re-encode");
            assert_eq!(
                decode_blob_list_reply(&buf[..len]),
                Ok(BlobListing::Whole(listing))
            );
            if !listing.is_empty() {
                let len = encode_blob_list_reply(listing, capacity - 1, &mut buf)
                    .expect("a capacity refusal must encode");
                assert_eq!(
                    decode_blob_list_reply(&buf[..len]),
                    Ok(BlobListing::NeedsCapacity(listing.len()))
                );
            }
        }
        Ok(BlobListing::NeedsCapacity(needed)) => {
            assert!(needed > 0 && needed <= APPDATA_BLOB_LIST_MAX);
            assert!(needed.is_multiple_of(APPDATA_BLOB_ENTRY_LEN));
        }
        Err(_) => {}
    }
    if let Ok(quota) = decode_quota_reply(bytes) {
        let mut buf = [0u8; APPDATA_QUOTA_REPLY_LEN];
        let len = encode_quota_reply(&quota, &mut buf).expect("an accepted quota must re-encode");
        assert_eq!(decode_quota_reply(&buf[..len]), Ok(quota));
    }
    // A temporary-file reply carries a name the caller hands straight back to
    // a release, so an accepted one must already be inside the store-name
    // grammar — never a fragment a caller could compose a path from.
    if let Ok((handle, name)) = decode_temp_reply(bytes) {
        assert_ne!(handle, 0, "a decoded grant handle is never the invalid one");
        assert!(tairix_abi::appdata_ipc::validate_bulk_name(name).is_ok());
        let mut buf = [0u8; APPDATA_TEMP_REPLY_LEN];
        let len =
            encode_temp_reply(handle, name, &mut buf).expect("an accepted reply must re-encode");
        assert_eq!(decode_temp_reply(&buf[..len]), Ok((handle, name)));
    }
}

/// Drive every ABI decoder on `bytes`.
///
/// Returns silently. The contract is "must not panic for any input"; a
/// successful decode is additionally required to round-trip through its
/// matching encoder.
fn exercise(bytes: &[u8]) {
    if let Ok(header) = IpcMessageHeader::from_bytes(bytes) {
        let encoded = header.to_le_bytes();
        let redecoded = IpcMessageHeader::from_bytes(&encoded)
            .expect("round-trip of an accepted header must succeed");
        assert_eq!(header, redecoded);
    }
    if let Ok(header) = ManifestHeader::from_bytes(bytes) {
        let encoded = header.to_le_bytes();
        let redecoded = ManifestHeader::from_bytes(&encoded)
            .expect("round-trip of an accepted header must succeed");
        assert_eq!(header, redecoded);
    }
    if let Ok(header) = AppInfoHeader::from_bytes(bytes) {
        let redecoded = AppInfoHeader::from_bytes(&header.to_le_bytes())
            .expect("round-trip of an accepted header must succeed");
        assert_eq!(header, redecoded);
        // The publisher classification is total over every decodable
        // manifest, and both derived messages are fixed-size and labelled,
        // so a hostile header can neither panic nor produce an unlabelled
        // message some other signature could be replayed into.
        let _ = header.publisher_binding();
        assert!(header
            .publisher_cert_message()
            .starts_with(PUBLISHER_CERT_CONTEXT));
        assert!(header
            .publisher_id_preimage()
            .starts_with(PUBLISHER_ID_CONTEXT));
    }
    if let Ok(origin) = Origin::from_bytes(bytes) {
        let redecoded = Origin::from_bytes(&origin.to_le_bytes())
            .expect("round-trip of an accepted origin must succeed");
        assert_eq!(origin, redecoded);
        // An accepted origin's app identity is whole or absent, never half:
        // the identifier is inside the grammar that keeps it a legal store
        // name, and it never appears without a publisher to own it.
        if let Some(app) = origin.app() {
            assert!(tairix_abi::validate_bundle_id(app.bundle_id()).is_ok());
            assert!(!app.publisher().is_none());
        }
    }
    if let Ok(header) = SysinfoRequestHeader::from_bytes(bytes) {
        let redecoded = SysinfoRequestHeader::from_bytes(&header.to_le_bytes())
            .expect("round-trip of an accepted header must succeed");
        assert_eq!(header, redecoded);
    }
    exercise_service_manifest(bytes);
    exercise_service_control(bytes);
    exercise_users_admin(bytes);
    exercise_notice_payloads(bytes);
    exercise_sysinfo(bytes);
    exercise_seatmgr(bytes);
    exercise_display_ipc(bytes);
    exercise_font_ipc(bytes);
    exercise_window_ipc(bytes);
    exercise_notify_ipc(bytes);
    exercise_pinboard_ipc(bytes);
    exercise_sound_cue(bytes);
    exercise_settings_ipc(bytes);
    exercise_appdata_ipc(bytes);
    exercise_switchboard_ipc(bytes);
    exercise_net_socket(bytes);
    exercise_net_channel(bytes);
    exercise_discovery(bytes);
    exercise_service_types(bytes);
    exercise_netshare(bytes);
    exercise_netattach(bytes);
    exercise_imageattach(bytes);
    exercise_volume_requests(bytes);
    exercise_elevate(bytes);
    exercise_desktop_children(bytes);
    if let Ok(time) = Time64::from_bytes(bytes) {
        let redecoded = Time64::from_bytes(&time.to_le_bytes())
            .expect("round-trip of an accepted instant must succeed");
        assert_eq!(time, redecoded);
    }
    if let Ok(duration) = Duration64::from_bytes(bytes) {
        let redecoded = Duration64::from_bytes(&duration.to_le_bytes())
            .expect("round-trip of an accepted duration must succeed");
        assert_eq!(duration, redecoded);
    }
    exercise_input(bytes);
    exercise_rlimit(bytes);
    if let Ok(name) = PortName::from_bytes(bytes) {
        let redecoded = PortName::from_bytes(&name.to_le_bytes())
            .expect("round-trip of an accepted port name must succeed");
        assert_eq!(name, redecoded);
    }
    if let Ok(lib) = NeededLibrary::decode(bytes) {
        let redecoded = NeededLibrary::decode(&lib.to_le_bytes())
            .expect("round-trip of an accepted needed-library record must succeed");
        assert_eq!(lib, redecoded);
    }
    // The whole-image loader has no single round-trip encoder (the builder is
    // test-only), so the contract here is the "must not panic for any
    // input"; an accepted image must additionally re-parse deterministically
    // and yield resolvable needed-library references.
    if let Ok(image) = LoadImage::parse(bytes, &FUZZ_CFI_TAG) {
        let reparsed = LoadImage::parse(bytes, &FUZZ_CFI_TAG)
            .expect("re-parse of an accepted load image must succeed");
        assert_eq!(image, reparsed);
        for name in image.needed_libraries() {
            assert!(!name.is_empty());
        }
    }
    exercise_process(bytes);
    exercise_usb_urb(bytes);
    exercise_blkio(bytes);
    exercise_fs(bytes);
    exercise_fsserve(bytes);
    exercise_introspect(bytes);
}

/// The served-filesystem protocol, both directions: a request the driver
/// accepts re-encodes to itself, a reply the kernel accepts honours the
/// request it answers and re-encodes to itself, and the serve frames
/// round-trip.
fn exercise_fsserve(bytes: &[u8]) {
    use tairix_abi::driver::filesystem::NodeId;
    use tairix_abi::fsserve::{
        decode_reply, decode_request, encode_reply, encode_request, Answer, DirReply, Request,
        ServeFrame, ServeGrant, Span, FSSERVE_REPLY_MAX, FSSERVE_REQUEST_MAX,
    };
    if let Ok((class, request)) = decode_request(bytes) {
        let mut out = std::vec![0u8; FSSERVE_REQUEST_MAX];
        let len =
            encode_request(&request, class, &mut out).expect("an accepted request must re-encode");
        assert_eq!(&out[..len], bytes);
    }
    let node = NodeId::from_raw(7);
    let span = Span::new(0, 512).expect("a span");
    let asked = [
        Request::NodeInfo { node },
        Request::Lookup {
            dir: node,
            name: b"x",
        },
        Request::ReadAt {
            file: node,
            offset: 0,
            span,
        },
        Request::ReadLink {
            link: node,
            cap: 64,
        },
        Request::SeekRegion {
            file: node,
            offset: 9,
            region: tairix_abi::fs::SeekRegion::Data,
        },
        Request::ReadDir {
            dir: node,
            cursor: 0,
            after: b"",
        },
        Request::Security { node },
        Request::Stats,
        Request::GetAttr {
            node,
            key: b"user.k",
            cap: 16,
        },
        Request::ListAttr {
            node,
            index: 0,
            cap: 16,
        },
        Request::Pin { node },
        Request::Unpin { pinned: node },
        Request::Flush,
        Request::Label,
        Request::SetTimes {
            node,
            change: tairix_abi::TimesChange::default(),
        },
    ];
    for request in asked {
        let Ok(reply) = decode_reply(bytes, &request) else {
            continue;
        };
        let mut out = std::vec![0u8; FSSERVE_REPLY_MAX];
        let len = match reply.result {
            Ok(Answer::Entries(batch)) => {
                let mut rebuilt = DirReply::new(&mut out).expect("a reply buffer");
                for (entry, name) in &batch {
                    rebuilt
                        .push(&entry, name)
                        .expect("an accepted entry re-encodes");
                }
                rebuilt
                    .finish(batch.end(), reply.state)
                    .expect("an accepted batch re-encodes")
            }
            result => encode_reply(request.op(), reply.state, result, &mut out)
                .expect("an accepted reply must re-encode"),
        };
        assert_eq!(&out[..len], bytes, "{request:?}");
        if let Ok(Answer::Count(count)) = reply.result {
            assert!(count as usize <= span.size());
        }
    }
    if let Ok(frame) = ServeFrame::decode(bytes) {
        assert_eq!(&frame.encode()[..], bytes);
    }
    if let Ok(grant) = ServeGrant::decode(bytes, tairix_abi::fsserve::Lanes::ONE) {
        assert_eq!(&grant.encode()[..], bytes);
    }
}

/// Drive the System Information introspection decoders on `bytes`.
///
/// Split out of [`exercise`] so each helper stays a single, readable unit;
/// the contract is identical (must not panic for any input; an accepted
/// decode round-trips through its matching encoder). These are the decoders a
/// `sysinfo` client feeds with bytes a possibly-hostile server produced: the
/// framed reply a client parses off the synchronous call transport, and the
/// closed introspection-domain selector.
fn exercise_introspect(bytes: &[u8]) {
    // The reply frame is untrusted server output. On success the decoder
    // returns a borrowed payload slice; re-framing that payload must yield
    // exactly the original bytes (the status word was zero). A non-zero status
    // is either a defined server `Errno` or a fail-closed `OutOfRange` — never
    // a panic.
    if let Ok(payload) = decode_reply(bytes) {
        let mut buf = vec![0u8; SYSINFO_REPLY_STATUS_LEN + payload.len()];
        let written =
            encode_reply_ok(payload, &mut buf).expect("an accepted reply payload must re-frame");
        assert_eq!(&buf[..written], bytes);
    }
    if bytes.len() >= 4 {
        let raw = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if let Ok(domain) = IntrospectDomain::from_u32(raw) {
            // An accepted discriminant round-trips through its raw encoding.
            assert_eq!(IntrospectDomain::from_u32(domain.as_u32()), Ok(domain));
            assert_eq!(domain.as_u32(), raw);
        }
    }
}

/// Drive the `fs` wire decoders on `bytes`.
///
/// Split out of [`exercise`] so each helper stays a single, readable unit;
/// the contract is identical (must not panic for any input; an accepted
/// decode round-trips through its matching encoder). These are the
/// filesystem-ABI decoders a userland file client and the `fs_*` reply path
/// feed with buffers a possibly-hostile peer produced.
fn exercise_fs(bytes: &[u8]) {
    if let Ok(stat) = FileStat::decode(bytes) {
        let mut buf = [0u8; FileStat::WIRE_LEN];
        let written = stat
            .encode(&mut buf)
            .expect("an accepted FileStat must re-encode");
        assert_eq!(written, FileStat::WIRE_LEN);
        let redecoded =
            FileStat::decode(&buf).expect("round-trip of an accepted FileStat must succeed");
        assert_eq!(stat, redecoded);
    }
    if let Ok((entry, consumed)) = DirEntry::decode(bytes) {
        // The reported consumed length is exactly the record's encoded size,
        // so a reader walking a packed stream advances correctly.
        assert_eq!(consumed, entry.encoded_len());
        let mut buf = [0u8; DirEntry::MAX_LEN];
        let written = entry
            .encode_into(&mut buf)
            .expect("an accepted DirEntry must re-encode");
        assert_eq!(written, consumed);
        let (redecoded, reconsumed) =
            DirEntry::decode(&buf).expect("round-trip of an accepted DirEntry must succeed");
        assert_eq!(entry, redecoded);
        assert_eq!(reconsumed, consumed);
    }
    // The whole-stream walker must terminate on any input, make the forward
    // progress its contract states, and fuse after the first refusal — a
    // hostile stream ends the walk with one clean error, never a panic or a
    // stall.
    let mut walked = 0usize;
    let mut refused = false;
    for item in DirEntries::new(bytes) {
        assert!(!refused, "the walker must fuse after its first refusal");
        match item {
            Ok(entry) => walked += entry.encoded_len(),
            Err(_) => refused = true,
        }
        assert!(
            walked <= bytes.len(),
            "the walker must never claim more bytes than the stream holds"
        );
    }
    exercise_dir_changes(bytes);
    exercise_path_operands(bytes);
    // `FileKind`/`OpenFlags` decode from a scalar rather than a slice; derive
    // the scalar from the fuzz bytes so the boundary between accepted and
    // rejected values is still walked.
    if let Some(&raw) = bytes.first() {
        if let Ok(kind) = FileKind::from_u8(raw) {
            assert_eq!(FileKind::from_u8(kind.as_u8()), Ok(kind));
        }
    }
    if bytes.len() >= 4 {
        let raw = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if let Ok(flags) = OpenFlags::from_bits(raw) {
            assert_eq!(OpenFlags::from_bits(flags.bits()), Ok(flags));
        }
    }
}

/// Drive the records the descriptor-relative calls copy in from a caller: an
/// accepted `PathAt` names a path a call may take and re-encodes byte for
/// byte, and an accepted `NodeExpect` and `TimesChange` do the same.
fn exercise_path_operands(bytes: &[u8]) {
    if let Some(raw) = bytes.first_chunk::<{ tairix_abi::TimesChange::WIRE_LEN }>() {
        if let Ok(change) = tairix_abi::TimesChange::from_le_bytes(raw) {
            assert_eq!(
                &change.to_le_bytes(),
                raw,
                "a TimesChange round-trips byte for byte"
            );
        }
    }
    if let Some(raw) = bytes.first_chunk::<{ PathAt::WIRE_LEN }>() {
        if let Ok(at) = PathAt::from_le_bytes(raw) {
            assert!(at.path != 0, "an accepted PathAt names an address");
            let len = usize::try_from(at.len).expect("a path length fits usize");
            assert!(
                (1..=FS_PATH_MAX).contains(&len),
                "an accepted PathAt is in bounds"
            );
            assert_eq!(&at.to_le_bytes(), raw, "a PathAt round-trips byte for byte");
        }
    }
    if let Some(raw) = bytes.first_chunk::<{ NodeExpect::WIRE_LEN }>() {
        if let Ok(expect) = NodeExpect::from_le_bytes(raw) {
            assert_eq!(
                &expect.to_le_bytes(),
                raw,
                "a NodeExpect round-trips byte for byte"
            );
        }
    }
}

/// Drive the directory-watch batch decoder on `bytes`: an accepted batch
/// re-encodes byte for byte, record by record, and a refused one is refused
/// whole.
fn exercise_dir_changes(bytes: &[u8]) {
    let Ok(batch) = DirChangeBatch::decode(bytes) else {
        return;
    };
    let mut out = vec![0u8; bytes.len()];
    let changes: Vec<DirChange<'_>> = batch.changes().collect();
    let count = u32::try_from(changes.len()).expect("a batch's count fits its header");
    let mut at = DirChangeBatch::encode_header(&mut out, batch.status, batch.more, count)
        .expect("an accepted header re-encodes");
    for change in &changes {
        at += change
            .encode_into(&mut out[at..])
            .expect("an accepted record re-encodes");
    }
    assert_eq!(&out[..at], bytes, "a batch round-trips byte for byte");
}

/// Drive the USB transport decoders on `bytes`.
///
/// Split out of [`exercise`] so each helper stays a single, readable unit;
/// the contract is identical (must not panic; an accepted decode re-encodes
/// to the very bytes that carried it). The completion frame has no struct,
/// so its decoder is exercised directly for the "must not panic" half of the
/// contract.
fn exercise_usb_urb(bytes: &[u8]) {
    use tairix_abi::usb_urb::{IsoGrant, IsoNotify, UsbRequest, USB_REQUEST_MAX_LEN};
    if let Ok(req) = UsbRequest::decode(bytes) {
        let mut buf = [0u8; USB_REQUEST_MAX_LEN];
        let n = req
            .encode(&mut buf)
            .expect("an accepted USB request must re-encode");
        assert_eq!(
            &buf[..n],
            bytes,
            "a request decodes only from its own bytes"
        );
    }
    if let Ok(grant) = IsoGrant::decode(bytes) {
        assert_eq!(&grant.encode()[..], bytes);
    }
    if let Ok(notify) = IsoNotify::decode(bytes) {
        assert_eq!(&notify.encode()[..], bytes);
    }
    // The completion decoder accepts any byte slice and either reports the
    // transferred count or a fail-closed errno; the contract is that it never
    // panics for an arbitrary input.
    let _ = tairix_abi::usb_urb::decode_completion(bytes);
    if let Ok(report) = tairix_abi::usb_urb::ReportCompletion::decode(bytes) {
        let mut out = [0u8; tairix_abi::usb_urb::REPORT_COMPLETION_LEN];
        let n = report
            .encode(&mut out)
            .expect("a decoded report re-encodes");
        assert_eq!(&out[..n], bytes);
    }
}

/// Drive the block-service transport decoders on `bytes`.
///
/// Split out of [`exercise`] so each helper stays a single, readable unit;
/// the contract is identical (must not panic; an accepted decode round-trips
/// through its encoder). The completion decoder is exercised directly for
/// the "must not panic" half of the contract, exactly as the URB one.
fn exercise_blkio(bytes: &[u8]) {
    use tairix_abi::blkio::{BlkRequest, BLK_REQUEST_LEN};
    if let Ok(req) = BlkRequest::decode(bytes) {
        let mut buf = [0u8; BLK_REQUEST_LEN];
        req.encode(&mut buf)
            .expect("an accepted block-service request must re-encode");
        let redecoded = BlkRequest::decode(&buf)
            .expect("round-trip of an accepted block-service request must succeed");
        assert_eq!(req, redecoded);
    }
    let _ = tairix_abi::blkio::decode_completion(bytes);
    // The full health-axis decoder must also never panic and must fail
    // closed to `Fatal`/`DeviceFault` on a truncated or unknown-status frame
    // rather than reading garbage as a valid completion (`plans/FIX-IO.md`
    // IO1). The returned outcome is always self-consistent: a data-valid
    // status carries the geometry, every other status carries an error, and
    // only a reissuable one can hurry its reissue.
    let outcome = tairix_abi::blkio::decode_outcome(bytes);
    assert_eq!(outcome.status.data_valid(), outcome.data().is_ok());
    assert!(
        outcome.status.is_retryable() || outcome.reissue == tairix_abi::blkio::BlkReissue::Paced
    );
}

/// The seat's input records: an accepted pointer record, timed pointer
/// record, key record or touch frame re-encodes to itself, and a frame carries
/// at most ten contacts.
fn exercise_input(bytes: &[u8]) {
    if let Ok(event) = PointerInput::from_bytes(bytes) {
        let redecoded = PointerInput::from_bytes(&event.to_le_bytes())
            .expect("round-trip of an accepted pointer event must succeed");
        assert_eq!(event, redecoded);
    }
    if let Ok(timed) = TimedPointer::from_bytes(bytes) {
        let redecoded = TimedPointer::from_bytes(&timed.to_le_bytes())
            .expect("round-trip of an accepted timed pointer record must succeed");
        assert_eq!(timed, redecoded);
    }
    if let Ok(event) = KeyInput::from_bytes(bytes) {
        let redecoded = KeyInput::from_bytes(&event.to_le_bytes())
            .expect("round-trip of an accepted key event must succeed");
        assert_eq!(event, redecoded);
    }
    if let Ok(edge) = KeyEdge::from_bytes(bytes) {
        assert_eq!(KeyEdge::from_bytes(&edge.to_le_bytes()), Ok(edge));
    }
    if let Ok(frame) = TouchFrame::from_bytes(bytes) {
        assert!(frame.contacts().len() <= TOUCH_CONTACTS_MAX);
        let redecoded = TouchFrame::from_bytes(&frame.to_le_bytes())
            .expect("round-trip of an accepted touch frame must succeed");
        assert_eq!(frame, redecoded);
    }
}

/// Drive the resource-limit decoder on `bytes`.
///
/// Split out of [`exercise`] to keep that function within the line budget;
/// the contract is identical (must not panic; an accepted decode round-trips
/// through its encoder and is well-formed).
fn exercise_rlimit(bytes: &[u8]) {
    if let Ok(limit) = ResourceLimit::decode(bytes) {
        let redecoded = ResourceLimit::decode(&limit.encode())
            .expect("round-trip of an accepted resource limit must succeed");
        assert_eq!(limit, redecoded);
        // An accepted limit is always well-formed (`soft <= hard`).
        assert!(limit.is_well_formed());
    }
    if let Ok(rec) = ResourceLimitRecord::from_bytes(bytes) {
        let redecoded = ResourceLimitRecord::from_bytes(&rec.to_le_bytes())
            .expect("round-trip of an accepted resource-limit record must succeed");
        assert_eq!(rec, redecoded);
        // The embedded limit is always well-formed and the reserved word zero.
        assert!(rec.limit.is_well_formed());
        assert_eq!(rec.reserved, 0);
    }
}

/// Drive the `process` startup-vector decoders on `bytes`.
///
/// Split out of [`exercise`] so each helper stays a single, readable unit;
/// the contract is identical (must not panic; an accepted decode round-trips
/// or re-parses deterministically).
fn exercise_process(bytes: &[u8]) {
    if let Ok(header) = ProcessStartHeader::from_bytes(bytes) {
        let redecoded = ProcessStartHeader::from_bytes(&header.to_le_bytes())
            .expect("round-trip of an accepted start header must succeed");
        assert_eq!(header, redecoded);
    }
    if let Ok(slot) = StringSlot::from_bytes(bytes) {
        let redecoded = StringSlot::from_bytes(&slot.to_le_bytes())
            .expect("round-trip of an accepted string slot must succeed");
        assert_eq!(slot, redecoded);
    }
    if let Ok(view) = ProcessStart::parse(bytes) {
        // The view borrows `bytes`; re-parsing the same bytes must be
        // deterministic, and every accepted string must resolve.
        let reparsed = ProcessStart::parse(bytes)
            .expect("re-parse of an accepted startup vector must succeed");
        assert_eq!(view, reparsed);
        for i in 0..view.arg_count() {
            assert!(view.arg(i).is_some());
        }
        for i in 0..view.env_count() {
            assert!(view.env(i).is_some());
        }
    }
    exercise_process_builder(bytes);
    exercise_spawn_attach(bytes);
}

/// An accepted spawn attach block — untrusted syscall input — re-encodes to a
/// block that parses back to the same selectors, and a sandbox block always
/// holds its worker to a finite memory ceiling and thread bound and never
/// takes the spawner's terminal.
fn exercise_spawn_attach(bytes: &[u8]) {
    if let Ok(attach) = SpawnAttach::parse(bytes) {
        let reparsed = SpawnAttach::parse(&attach.to_le_bytes())
            .expect("round-trip of an accepted attach block must succeed");
        assert_eq!(attach, reparsed);
        if attach.is_sandbox() {
            assert!(
                !attach.hands_over_foreground(),
                "a sandbox block took the spawner's terminal"
            );
            for kind in [
                tairix_abi::LimitKind::AddressSpaceBytes,
                tairix_abi::LimitKind::Threads,
            ] {
                assert!(
                    attach
                        .limits
                        .get(kind)
                        .is_some_and(|limit| limit.hard != tairix_abi::RLIMIT_INFINITY),
                    "a sandbox block left {kind:?} unbounded"
                );
            }
        }
    }
}

/// Drive the production startup-vector *builder* on `bytes`.
///
/// The fuzz bytes are split on `0xFF` into argument/environment strings and
/// fed to [`tairix_abi::process::write_into`]; an accepted build must parse
/// back to exactly those strings, and a rejected build (e.g. an embedded NUL)
/// must fail closed rather than panic.
fn exercise_process_builder(bytes: &[u8]) {
    let mut parts: Vec<&[u8]> = bytes.split(|&b| b == 0xFF).collect();
    // Keep the builder cheap and comfortably within the abi-v1 limits.
    parts.truncate(8);
    let split = parts.len() / 2;
    let (args, env) = parts.split_at(split);

    let mut seed = [0u8; 8];
    let take = core::cmp::min(8, bytes.len());
    seed[..take].copy_from_slice(&bytes[..take]);
    let canary = u64::from_le_bytes(seed);
    // Distinct values in the other fields, to prove each round-trips
    // independently of the canary; a heap region of either form, whole pages
    // or not, which the builder must refuse rather than write.
    let cpu_features = canary.rotate_left(17) ^ 0x0F0F_0F0F_0F0F_0F0F;
    let heap = tairix_abi::HeapRegion {
        base: canary.rotate_left(29) & !0xF00,
        len: canary.rotate_left(41) & !0xF00,
    };
    let facts = tairix_abi::StartFacts {
        canary,
        cpu_features,
        heap,
    };

    let Ok(len) = tairix_abi::process::encoded_len(args, env) else {
        return;
    };
    let mut buf = vec![0u8; len];
    let Ok(written) = tairix_abi::process::write_into(&mut buf, args, env, &facts) else {
        // A rejected build (an embedded NUL, a malformed heap region) is a
        // fail-closed outcome.
        return;
    };
    assert!(heap.is_well_formed(), "a malformed heap region was written");
    assert_eq!(written, len);
    let view = ProcessStart::parse(&buf).expect("a freshly built block must parse");
    assert_eq!(view.arg_count() as usize, args.len());
    assert_eq!(view.env_count() as usize, env.len());
    assert_eq!(view.canary(), canary);
    assert_eq!(view.cpu_features().bits(), cpu_features);
    assert_eq!(view.heap(), heap);
    let mut idx: u32 = 0;
    for a in args {
        assert_eq!(view.arg(idx), Some(*a));
        idx += 1;
    }
    idx = 0;
    for e in env {
        assert_eq!(view.env(idx), Some(*e));
        idx += 1;
    }
}

/// Every bit of every canonical timed pointer record, flipped: each result is
/// refused or round-trips. Random bytes almost never pass the record's magic,
/// so its time is reached only from a canonical record.
#[test]
fn timed_pointer_records_with_flipped_bits_round_trip_or_are_refused() {
    let records = [
        PointerInput::MovedBy { dx: -7, dy: 300 },
        PointerInput::Pressed(PointerButtonCode::Primary),
        PointerInput::Released(PointerButtonCode::Secondary),
        PointerInput::Scrolled { dx: 0, dy: -120 },
    ];
    for (input, at_ns) in records
        .into_iter()
        .zip([0, 1, u64::MAX, 0x0102_0304_0506_0708])
    {
        let canonical = TimedPointer { input, at_ns }.to_le_bytes();
        assert_eq!(
            TimedPointer::from_bytes(&canonical),
            Ok(TimedPointer { input, at_ns })
        );
        for bit in 0..TimedPointer::WIRE_LEN * 8 {
            let mut flipped = canonical;
            flipped[bit / 8] ^= 1 << (bit % 8);
            exercise_input(&flipped);
            if bit >= PointerInput::WIRE_LEN * 8 {
                assert_eq!(
                    TimedPointer::from_bytes(&flipped).map(|timed| timed.input),
                    Ok(input),
                    "a flipped time leaves the record as it was (bit {bit})"
                );
            }
        }
    }
}

/// Every bit of every canonical key record, flipped: each result is refused or
/// round-trips, and a flipped physical key either names another real key,
/// leaving what was typed and the modifiers as they were, or is refused. Random
/// bytes almost never pass the record's magic, so its physical key is reached
/// only from a canonical record.
#[test]
fn key_records_with_flipped_bits_round_trip_or_are_refused() {
    use tairix_abi::input::{KeyValue, Modifiers, NamedKeyCode, PhysicalKey};
    use tairix_abi::Errno;
    let records = [
        KeyInput::Pressed {
            key: Some(KeyValue::Char('#')),
            modifiers: Modifiers {
                shift: true,
                meta: true,
                ..Modifiers::default()
            },
            physical: PhysicalKey::DIGIT_3,
        },
        KeyInput::Released {
            key: Some(KeyValue::Named(NamedKeyCode::Escape)),
            modifiers: Modifiers::default(),
            physical: PhysicalKey::ESCAPE,
        },
        KeyInput::Pressed {
            key: None,
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            physical: PhysicalKey::LEFT_CTRL,
        },
        KeyInput::Released {
            key: None,
            modifiers: Modifiers::default(),
            physical: PhysicalKey::CAPS_LOCK,
        },
    ];
    // The record's last half-word is its physical key.
    let physical_bits = (KeyInput::WIRE_LEN - 2) * 8;
    for record in records {
        let canonical = record.to_le_bytes();
        assert_eq!(KeyInput::from_bytes(&canonical), Ok(record));
        for bit in 0..KeyInput::WIRE_LEN * 8 {
            let mut flipped = canonical;
            flipped[bit / 8] ^= 1 << (bit % 8);
            exercise_input(&flipped);
            if bit < physical_bits {
                continue;
            }
            match KeyInput::from_bytes(&flipped) {
                Ok(read) => {
                    assert_ne!(read.physical(), record.physical(), "bit {bit}");
                    assert_eq!(read.key(), record.key(), "bit {bit}");
                    assert_eq!(read.modifiers(), record.modifiers(), "bit {bit}");
                    assert_eq!(read.is_press(), record.is_press(), "bit {bit}");
                }
                Err(err) => assert_eq!(err, Errno::OutOfRange, "bit {bit}"),
            }
        }
    }
}

/// Every bit of every canonical key edge, flipped: each result is refused or
/// round-trips, and is never read as the edge it was.
#[test]
fn key_edges_with_flipped_bits_round_trip_or_are_refused() {
    use tairix_abi::input::PhysicalKey;
    for edge in [
        KeyEdge {
            key: PhysicalKey::A,
            pressed: true,
        },
        KeyEdge {
            key: PhysicalKey::RIGHT_GUI,
            pressed: false,
        },
    ] {
        let canonical = edge.to_le_bytes();
        assert_eq!(KeyEdge::from_bytes(&canonical), Ok(edge));
        for bit in 0..KeyEdge::WIRE_LEN * 8 {
            let mut flipped = canonical;
            flipped[bit / 8] ^= 1 << (bit % 8);
            exercise_input(&flipped);
            assert_ne!(KeyEdge::from_bytes(&flipped), Ok(edge), "bit {bit}");
        }
    }
}

/// Every bit of every canonical attach-block shape, flipped: each result is
/// refused or round-trips, a sandbox block never parses with any session but
/// the one anchored at its owner, and a seat is only ever given to a login
/// session the child founds. Random bytes almost never reach this far into the
/// parser, since the length and version must match first.
#[test]
fn spawn_attach_blocks_with_flipped_bits_round_trip_or_are_refused() {
    let explicit = [
        FdWire::Handle(4),
        FdWire::Handle(5),
        FdWire::Closed,
        FdWire::Closed,
    ];
    let instance = tairix_abi::ProcId::from_raw([0x3C; 16]);
    let shapes = [
        SpawnAttach::INHERIT,
        SpawnAttach::sandbox(explicit, 16 << 20),
        SpawnAttach::drawing(explicit, 64 << 20, 4, 0x5A),
        SpawnAttach {
            limits: SpawnLimits::INHERIT.lowering(
                tairix_abi::LimitKind::OpenFiles,
                tairix_abi::ResourceLimit { soft: 8, hard: 64 },
            ),
            ..SpawnAttach::INHERIT
        },
        SpawnAttach {
            session: SpawnSession::New,
            ..SpawnAttach::INHERIT
        },
        SpawnAttach {
            session: SpawnSession::Anchored,
            ..SpawnAttach::INHERIT
        },
        SpawnAttach {
            flags: tairix_abi::SPAWN_FLAG_FOREGROUND,
            ..SpawnAttach::INHERIT
        },
        SpawnAttach {
            session: SpawnSession::Join(instance),
            wires: [FdWire::InheritSlot(1); STD_STREAM_COUNT],
            target_uid: 1000,
            console: 2,
            ..SpawnAttach::INHERIT
        },
        SpawnAttach {
            session: SpawnSession::New,
            target_uid: 1000,
            ..SpawnAttach::INHERIT
        }
        .with_seat(3),
    ];
    for shape in shapes {
        let canonical = shape.to_le_bytes();
        assert_eq!(SpawnAttach::parse(&canonical), Ok(shape));
        for bit in 0..SPAWN_ATTACH_LEN * 8 {
            let mut flipped = canonical;
            flipped[bit / 8] ^= 1 << (bit % 8);
            exercise_spawn_attach(&flipped);
            if let Ok(parsed) = SpawnAttach::parse(&flipped) {
                if parsed.is_sandbox() {
                    assert_eq!(parsed.session, SpawnSession::Anchored, "bit {bit}");
                }
                if parsed.given_seat().is_some() {
                    assert_eq!(parsed.session, SpawnSession::New, "bit {bit}");
                    assert_ne!(parsed.target_uid, SPAWN_UID_INHERIT, "bit {bit}");
                }
            }
        }
    }
}

/// One served-filesystem request of each argument shape, encoded.
fn fsserve_request_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::driver::filesystem::{
        AclModel, AllocationClass, NodeId, NodeKind, NodeSecurity, SecurityAcl, SecuritySubject,
    };
    use tairix_abi::fsserve::{encode_request, Request, Span, FSSERVE_REQUEST_MAX};
    let node = NodeId::from_raw(7);
    let span = Span::new(16, 512).expect("a span");
    let mut record = NodeSecurity::new(0o640, 1, 2);
    record.acl_model = AclModel::Posix {
        group_obj: 0o5,
        mask: 0o7,
    };
    record
        .push_acl(SecurityAcl {
            subject: SecuritySubject::Group(3),
            perms: 0o6,
        })
        .expect("room for an entry");
    let requests = [
        Request::Lookup {
            dir: node,
            name: b"name",
        },
        Request::ReadAt {
            file: node,
            offset: 3,
            span,
        },
        Request::ReadDir {
            dir: node,
            cursor: 5,
            after: b"prev",
        },
        Request::Pin { node },
        Request::Unpin { pinned: node },
        Request::ReleasePins,
        Request::Create {
            dir: node,
            name: b"n",
            kind: NodeKind::Directory,
            record,
        },
        Request::CreateLink {
            dir: node,
            name: b"l",
            target: b"../t",
            record,
        },
        Request::WriteAt {
            file: node,
            offset: 9,
            span,
        },
        Request::Truncate {
            file: node,
            size: 4,
        },
        Request::Punch {
            file: node,
            offset: 8,
            len: 16,
        },
        Request::Rename {
            src_dir: node,
            src_name: b"a",
            dst_dir: node,
            dst_name: b"b",
        },
        Request::SetSecurity {
            node,
            security: NodeSecurity::new(0o640, 1, 2),
        },
        Request::SetAttr {
            node,
            key: b"user.k",
            value: b"v",
        },
        Request::Release {
            span: Span::new(0, tairix_abi::fsserve::FSSERVE_WINDOW_LEN).expect("a span"),
        },
        Request::SetLabel {
            title: tairix_abi::driver::filesystem::VolumeTitle::new("Disc 1").expect("a title"),
        },
        Request::SetTimes {
            node,
            change: tairix_abi::TimesChange {
                accessed: tairix_abi::StampChange::Keep,
                modified: tairix_abi::StampChange::At(tairix_abi::time::Time64::from_secs(7)),
                nearest: false,
            },
        },
    ];
    requests
        .iter()
        .map(|request| {
            let mut out = std::vec![0u8; FSSERVE_REQUEST_MAX];
            let len = encode_request(request, AllocationClass::System, &mut out).expect("encodes");
            out.truncate(len);
            out
        })
        .collect()
}

/// One served-filesystem reply of each answer shape, a listing, and the two
/// serve frames, encoded.
fn fsserve_reply_frames() -> std::vec::Vec<std::vec::Vec<u8>> {
    use tairix_abi::driver::filesystem::{
        DirEntry, NameMatching, NodeId, NodeIdentity, NodeInfo, NodeKind, NodeTimes, Unpinned,
        VolumeStats,
    };
    use tairix_abi::fsserve::{
        encode_reply, Answer, DirEnd, DirReply, Op, ServeFrame, ServeGrant, ServeOffer,
        ServerState, FSSERVE_REPLY_MAX, FSSERVE_WINDOW_LEN,
    };
    use tairix_abi::time::Time64;
    let node = NodeId::from_raw(7);
    let info = NodeInfo {
        kind: NodeKind::RegularFile,
        nlink: 1,
        ino: 7,
        size: 9,
        allocated: 4096,
        times: NodeTimes {
            created: Time64::new(5, 6).expect("a time"),
            modified: Time64::UNIX_EPOCH,
            accessed: Time64::UNIX_EPOCH,
            changed: Time64::UNIX_EPOCH,
        },
        content_gen: 0,
    };
    let state = ServerState {
        unpublished: true,
        in_reserve: false,
    };
    let space = VolumeStats {
        block_size: 512,
        in_reserve: false,
        total_blocks: 9,
        free_blocks: 4,
        avail_blocks: 4,
        files: 0,
        files_free: 0,
    };
    let mut frames = std::vec::Vec::new();
    for (op, answer) in [
        (Op::NodeInfo, Answer::Info(info)),
        (Op::ReadAt, Answer::Count(100)),
        (Op::SeekRegion, Answer::Region(Some(20))),
        (Op::Stats, Answer::Stats(space)),
        (Op::GetAttr, Answer::Attr(Some(b"value"))),
        (Op::Pin, Answer::Node(node)),
        (Op::Unpin, Answer::Unpinned(Unpinned::Freed)),
        (
            Op::Label,
            Answer::Label(
                tairix_abi::driver::filesystem::VolumeTitle::new("Disc 1").expect("a title"),
            ),
        ),
        (Op::SetTimes, Answer::Kept(tairix_abi::TimesKept::Nearest)),
    ] {
        let mut out = std::vec![0u8; 256];
        let len = encode_reply(op, state, Ok(answer), &mut out).expect("encodes");
        out.truncate(len);
        frames.push(out);
    }
    let mut out = std::vec![0u8; FSSERVE_REPLY_MAX];
    let entry = DirEntry {
        node,
        info,
        next_cursor: 1,
    };
    let mut reply = DirReply::new(&mut out).expect("a reply");
    reply.push(&entry, b"one").expect("fits");
    let len = reply.finish(DirEnd::Ended, state).expect("finishes");
    out.truncate(len);
    frames.push(out);
    let offer = ServeOffer {
        root: node,
        name_matching: NameMatching::Exact,
        node_identity: NodeIdentity::Stable,
        attrs: true,
        title: true,
        title_apart: false,
        write_refusal: None,
        format: tairix_abi::volume::FormatName::Ext3,
    };
    frames.push(ServeFrame::Serve(offer).encode().to_vec());
    let grant = ServeGrant {
        endpoint: 1,
        window: 2,
        window_len: u32::try_from(FSSERVE_WINDOW_LEN).expect("a window length"),
    };
    frames.push(grant.encode().to_vec());
    frames
}

/// Every served-filesystem frame shape, each bit flipped in turn: a request
/// or reply either decodes to its own encoding or is refused, never panics.
#[test]
fn fsserve_frames_with_flipped_bits_round_trip_or_are_refused() {
    for frame in fsserve_request_frames()
        .into_iter()
        .chain(fsserve_reply_frames())
    {
        for bit in 0..frame.len() * 8 {
            let mut flipped = frame.clone();
            flipped[bit / 8] ^= 1 << (bit % 8);
            exercise_fsserve(&flipped);
        }
    }
}

#[test]
fn random_short_inputs_never_panic() {
    let mut rng = tairix_fuzzseed::Prng::new(tairix_fuzzseed::start(
        "random_short_inputs_never_panic",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut buf = [0u8; 256];
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    loop {
        for _ in 0..SMOKE_ITERATIONS {
            // Random size in [0, buf.len()].
            let size = rng.at_most(buf.len());
            rng.fill(&mut buf[..size]);
            exercise(&buf[..size]);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}

#[test]
fn structured_inputs_with_corrupted_fields_never_panic() {
    // Start from a well-formed IPC header, then bit-flip individual bytes
    // to walk the boundary between accepted and rejected.
    let mut base = IpcMessageHeader {
        magic: tairix_abi::IPC_MESSAGE_HEADER_MAGIC,
        version: 1,
        flags: 0,
        endpoint: 0xDEAD_BEEF_CAFE_F00D,
        sender: 0,
        payload_len: 16,
        reserved: 0,
    }
    .to_le_bytes();
    each_bit_flipped(&mut base, exercise);
}

/// Every saver message and every host message, each bit of each flipped in
/// turn: each must decode to its own encoding or be refused, never panic.
#[test]
fn structured_saver_messages_with_corrupted_fields_never_panic() {
    use tairix_abi::bounded_text::BoundedText;
    use tairix_abi::saver::SaverFeeds;
    use tairix_abi::saver_ipc::{
        HostMessage, NextFrame, SaverDamage, SaverMessage, SaverRegion, SlideOutcome, Start,
        WallReading, SAVER_HOST_MESSAGE_MAX, SAVER_MESSAGE_MAX,
    };
    use tairix_abi::Errno;
    let damage = SaverDamage::new(&[DamageRect {
        x: 1,
        y: 2,
        width_px: 3,
        height_px: 4,
    }])
    .ok();
    let saver = std::vec![
        SaverMessage::Ready,
        SaverMessage::Presented {
            serial: 9,
            damage,
            next: NextFrame::At(77),
        },
        SaverMessage::FontCall(FontRequest::Families.to_le_bytes()),
        SaverMessage::Keep {
            title: BoundedText::new("Dusk").expect("a title"),
            width: 8,
            height: 6,
        },
        SaverMessage::WantSlide(3),
        SaverMessage::Unstarted(Errno::OutOfMemory),
    ];
    let region = SaverRegion::new(16, 9, SaverFeeds::NONE).expect("a region");
    let host = std::vec![
        HostMessage::Start(Start::new(region, 100, RefreshRate::ASSUMED)),
        HostMessage::Frame {
            serial: 4,
            now_ns: 5,
            wall: WallReading::unset(6),
        },
        HostMessage::Slide {
            index: 2,
            outcome: SlideOutcome::Shown,
        },
        HostMessage::FontReply(Ok(&[1, 2, 3])),
        HostMessage::FontReply(Err(Errno::NotFound)),
        HostMessage::Kept { kept: true },
        HostMessage::MachineLost,
    ];
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for message in &saver {
        let mut out = [0u8; SAVER_MESSAGE_MAX];
        let len = message.encode(&mut out).expect("encodes");
        seeds.push(out[..len].to_vec());
    }
    for message in &host {
        let mut out = std::vec![0u8; SAVER_HOST_MESSAGE_MAX];
        let len = message.encode(&mut out).expect("encodes");
        out.truncate(len);
        seeds.push(out);
    }
    for mut base in seeds {
        exercise_saver_ipc(&base);
        each_bit_flipped(&mut base, exercise_saver_ipc);
    }
}

/// Every recorder message and every session message, each bit of each flipped
/// in turn: each must decode to its own encoding or be refused, never panic.
#[test]
fn structured_recorder_messages_with_corrupted_fields_never_panic() {
    use tairix_abi::recorder_ipc::{
        RecordEnding, RecordSound, RecordStart, RecorderDamage, RecorderMessage, RecorderSlot,
        SessionMessage, RECORDER_MESSAGE_MAX, RECORDER_SESSION_MESSAGE_MAX,
    };
    use tairix_abi::Errno;
    let damage = RecorderDamage::new(&[DamageRect {
        x: 1,
        y: 2,
        width_px: 3,
        height_px: 4,
    }])
    .expect("damage");
    let session = [
        SessionMessage::Start(RecordStart {
            slot: RecorderSlot::new(64, 48).expect("a slot"),
            sound: RecordSound::Desktop,
            output: 5,
            slots: [8, 9],
            started_ns: 6,
        }),
        SessionMessage::Frame {
            slot: 1,
            at_ns: 7,
            damage,
        },
        SessionMessage::Stop,
    ];
    let recorder = [
        RecorderMessage::Hello,
        RecorderMessage::Ready,
        RecorderMessage::Released { slot: 1 },
        RecorderMessage::Finished {
            bytes: 10,
            ending: RecordEnding::DiskFull,
        },
        RecorderMessage::Unstarted(Errno::PermissionDenied),
    ];
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for message in &session {
        let mut out = vec![0u8; RECORDER_SESSION_MESSAGE_MAX];
        let len = message.encode(&mut out).expect("encodes");
        out.truncate(len);
        seeds.push(out);
    }
    for message in &recorder {
        let mut out = [0u8; RECORDER_MESSAGE_MAX];
        let len = message.encode(&mut out).expect("encodes");
        seeds.push(out[..len].to_vec());
    }
    for mut base in seeds {
        exercise_recorder_ipc(&base);
        each_bit_flipped(&mut base, exercise_recorder_ipc);
    }
}

#[test]
fn structured_settings_frames_with_corrupted_fields_never_panic() {
    let network = tairix_abi::driver_store::SystemConfigFile::Network;
    let mut change = std::vec![0u8; SETTINGS_REQUEST_MAX];
    let len = encode_set(
        network,
        &[
            Setting::new("wan.ipv4.method", "static").expecting("dhcp"),
            Setting::new("wan.ipv4.gateway", ""),
        ],
        &mut change,
    )
    .expect("the change encodes");
    change.truncate(len);
    let mut read = [0u8; 16];
    let len = encode_read(network, &mut read).expect("the read encodes");
    let mut reply = std::vec![0u8; SETTINGS_REPLY_MAX];
    let reply_len =
        encode_settings_reply(Ok("wan.kind ethernet\n"), &mut reply).expect("the reply encodes");
    for seed in [change, read[..len].to_vec(), reply[..reply_len].to_vec()] {
        let mut base = seed;
        exercise_settings_ipc(&base);
        each_bit_flipped(&mut base, exercise);
    }
}

#[test]
fn structured_discovery_inputs_with_corrupted_fields_never_panic() {
    let mut seeds = discovery_request_seeds();
    seeds.push(discovery_reply_seed());
    for verb in ["browse", "publish"] {
        seeds.push(
            format!(
                "{verb} os.tairix.dns-sd 0101010101010101010101010101010101010101010101010101010101010101 _ipp._tcp\n"
            )
            .into_bytes(),
        );
    }
    for mut seed in seeds {
        exercise(&seed);
        each_bit_flipped(&mut seed, exercise);
    }
}

/// One discovery request of each kind, encoded.
fn discovery_request_seeds() -> Vec<Vec<u8>> {
    use tairix_abi::discovery_ipc::{
        DiscoveryRequest, Families, Query, ServiceTypeField, Transport,
    };
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for request in [
        DiscoveryRequest::Open { deliver_port: 9 },
        DiscoveryRequest::Start {
            session: 1,
            query: Query::Browse {
                service: ServiceTypeField {
                    name: b"ipp",
                    transport: Transport::Tcp,
                },
            },
        },
        DiscoveryRequest::Start {
            session: 1,
            query: Query::Host {
                name: b"\x07printer\x05local\x00",
                families: Families::BOTH,
            },
        },
        DiscoveryRequest::Start {
            session: 1,
            query: Query::Computers,
        },
        DiscoveryRequest::Collect {
            session: 1,
            capacity: 8192,
        },
        DiscoveryRequest::Publish {
            session: 1,
            instance: b"Hall Printer",
            service: ServiceTypeField {
                name: b"ipp",
                transport: Transport::Tcp,
            },
            port: 631,
            txt: b"\x06rp=ipp",
        },
    ] {
        let mut buf = vec![0u8; 512];
        let len = request.encode(&mut buf).expect("encodes");
        buf.truncate(len);
        seeds.push(buf);
    }
    seeds
}

/// A collect reply holding one entry of each kind.
fn discovery_reply_seed() -> Vec<u8> {
    use tairix_abi::discovery_ipc::{Answer, Change, CollectWriter, Entry, Membership, Standing};
    let mut reply = vec![0u8; 512];
    let mut writer = CollectWriter::new(&mut reply).expect("room");
    let mut interface = [0u8; 16];
    interface[..4].copy_from_slice(b"eth0");
    writer
        .push(&Entry::Answer {
            request: 2,
            interface,
            change: Change::Added,
            ttl: 120,
            answer: Answer::Instance { label: b"Hall" },
        })
        .expect("fits");
    writer
        .push(&Entry::Flush {
            request: 2,
            interface,
        })
        .expect("fits");
    writer
        .push(&Entry::Answer {
            request: 4,
            interface,
            change: Change::Added,
            ttl: 0,
            answer: Answer::Computer {
                key: 7,
                address: core::net::IpAddr::V4(core::net::Ipv4Addr::new(10, 0, 0, 9)),
                name: "PC",
                membership: Membership::Workgroup("WG"),
            },
        })
        .expect("fits");
    for standing in [
        Standing::Live {
            label: b"Hall",
            host: b"alpha-2",
        },
        Standing::Lapsed,
        Standing::Conflicted,
    ] {
        writer
            .push(&Entry::Publication {
                request: 5,
                interface,
                standing,
            })
            .expect("fits");
    }
    writer.push(&Entry::Released { request: 5 }).expect("fits");
    let len = writer.finish(true);
    reply.truncate(len);
    reply
}

/// Every bit of every canonical `netshare-v1` frame, flipped: random bytes
/// almost never carry the magic and version, so only a sweep from well-formed
/// frames walks each field's accept/reject boundary.
#[test]
fn structured_netshare_inputs_with_corrupted_fields_never_panic() {
    for mut seed in netshare_request_seeds()
        .into_iter()
        .chain(netshare_reply_seeds())
    {
        exercise(&seed);
        each_bit_flipped(&mut seed, exercise);
    }
}

const NETSHARE_SEED_PIN: tairix_abi::netshare_ipc::Pin = tairix_abi::netshare_ipc::Pin {
    server_guid: *b"0123456789abcdef",
    address: core::net::IpAddr::V4(core::net::Ipv4Addr::new(192, 0, 2, 7)),
};

/// One request of each kind, encoded: pinned, link-local, by offer, bare.
fn netshare_request_seeds() -> Vec<Vec<u8>> {
    use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use tairix_abi::netattach::OfferId;
    use tairix_abi::netshare_ipc::{
        Connect, Credentials, DialectFloor, Endpoint, NetshareRequest, NETSHARE_MAX_REQUEST,
        SMB_PORT,
    };
    let mut interface = [0u8; 16];
    interface[..4].copy_from_slice(b"eth0");
    let connect = Connect {
        endpoint: Endpoint {
            host: "nas.example",
            address: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7))),
            interface: None,
            port: SMB_PORT,
        },
        pin: Some(NETSHARE_SEED_PIN),
        floor: DialectFloor::Smb300,
        credentials: Credentials {
            user: "alice",
            domain: "WORKGROUP",
            password: Secret::new("hunter2"),
        },
    };
    let link_local = Connect {
        endpoint: Endpoint {
            host: "office.local",
            address: Some(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 7))),
            interface: Some(interface),
            port: 4450,
        },
        pin: None,
        floor: DialectFloor::Smb311,
        ..connect
    };
    [
        NetshareRequest::Shares {
            connect,
            special: true,
        },
        NetshareRequest::Mount {
            connect: link_local,
            share: "Backups",
            read_only: true,
        },
        NetshareRequest::Unmount {
            offer: OfferId::new(7).expect("nonzero"),
        },
        NetshareRequest::Mounts,
    ]
    .iter()
    .map(|request| {
        let mut buf = vec![0u8; NETSHARE_MAX_REQUEST];
        let len = request.encode(&mut buf).expect("encodes");
        buf.truncate(len);
        buf
    })
    .collect()
}

/// One reply of each kind, encoded, with a pin refusal and a reasoned one.
fn netshare_reply_seeds() -> Vec<Vec<u8>> {
    use tairix_abi::netattach::OfferId;
    use tairix_abi::netshare_ipc::{
        MountEntry, MountState, NetshareError, NetshareReply, Op, Records, Rejection, ShareEntry,
        Shares, NETSHARE_MAX_REPLY,
    };
    let pin = NETSHARE_SEED_PIN;
    let offer = OfferId::new(7).expect("nonzero");
    let shares = [
        ShareEntry {
            name: "share",
            special: false,
            remark: "The test share",
        },
        ShareEntry {
            name: "C$",
            special: true,
            remark: "",
        },
    ];
    let mounts = [MountEntry {
        offer,
        host: "nas.example",
        share: "share",
        read_only: false,
        state: MountState::Reconnecting,
    }];
    [
        NetshareReply::Shares(Shares {
            pin,
            hidden: 1,
            unnamed: 2,
            unlisted: 3,
            shares: Records::new(&shares),
        }),
        NetshareReply::Mounted { pin, offer },
        NetshareReply::Unmounted,
        NetshareReply::Mounts(Records::new(&mounts)),
        NetshareReply::Refused {
            op: Op::Mount,
            error: NetshareError::PinMismatch(pin),
        },
        NetshareReply::Refused {
            op: Op::Shares,
            error: NetshareError::Rejected(Rejection::Locked),
        },
        NetshareReply::Unreadable,
    ]
    .iter()
    .map(|reply| {
        let mut buf = vec![0u8; NETSHARE_MAX_REPLY];
        let len = reply.encode(&mut buf).expect("encodes");
        buf.truncate(len);
        buf
    })
    .collect()
}

#[test]
fn structured_cache_ledger_inputs_with_corrupted_fields_never_panic() {
    // A cache-ledger row is 128 bytes with a validated label, so a random
    // short input will essentially never produce one; only a bit-flip sweep
    // from a well-formed row actually walks its accept/reject boundary. It
    // is worth walking: on a report submission every one of these fields
    // arrives from another process.
    let mut row = CacheLedgerRecord::new(
        b"session.desktop-artwork",
        tairix_abi::sysinfo::CacheOwnerKind::DesktopSession,
        1,
        0,
    )
    .expect("a well-formed cache-ledger row encodes");
    row.origin = tairix_abi::sysinfo::CacheLedgerOrigin::SelfReported;
    row.reporter_pid = 41;
    row.payload_bytes = u64::MAX - 1;
    row.metadata_bytes = 4096;
    row.entries = 12;
    row.hits = 900;
    row.misses = 100;

    let mut base = row.to_le_bytes();
    each_bit_flipped(&mut base, exercise);
}

/// A mount record of the volume first published under an identity, one of its
/// twin and one titled, each bit flipped in turn: random bytes never reach the
/// check that an identity rides only with a key, nor the title and its flag, so
/// each is walked from a record carrying it.
#[test]
fn structured_mount_records_with_corrupted_fields_never_panic() {
    use tairix_abi::driver::filesystem::{MountFlags, VolumeStats, VolumeTitle};
    use tairix_abi::sysinfo::{MountAvailability, MountVolumeState};
    let record = |volume_id| {
        MountRecord::new(
            b"backup",
            b"/Storage/backup",
            b"fat32",
            MountFlags::NOEXEC,
            MountVolumeState {
                usage: VolumeStats::default(),
                availability: MountAvailability::Available,
                medium: None,
            },
            volume_id,
        )
        .expect("a well-formed mount record")
    };
    for seed in [
        record([0x5A; 16]),
        record([0xA5; 16]).with_identity([0x5A; 16]),
        record([0x5B; 16])
            .with_title(VolumeTitle::new("HOLIDAY").expect("a title"))
            .with_titled(true)
            .with_title_writes(true),
    ] {
        let mut base = seed.to_le_bytes();
        each_bit_flipped(&mut base, exercise);
    }
}

#[test]
fn structured_fs_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the filesystem decoders from
    // well-formed images: a `FileStat` and a packed `DirEntry`. Bit-flipping
    // each byte drives the kind/length/reserved-field checks without ever
    // panicking.
    let mut stat = [0u8; FileStat::WIRE_LEN];
    FileStat {
        kind: FileKind::Regular,
        acl: false,
        nlink: 2,
        size: 0xDEAD_BEEF,
        allocated: 0xF00D_0000,
        mode: 0o644,
        uid: 1000,
        gid: 1000,
        id: tairix_abi::FileId::NONE,
        // Non-trivial stamps so the bit-flip sweep also walks the
        // timestamp-decode branch of `FileStat::decode`.
        times: tairix_abi::NodeTimes {
            created: Time64::from_secs(-2_000_000_000),
            modified: Time64::new(4_000_000_000, 999_999_999).expect("canonical"),
            accessed: Time64::UNIX_EPOCH,
            changed: Time64::from_secs(1_700_000_000),
        },
        content_gen: 0,
    }
    .encode(&mut stat)
    .expect("a well-formed FileStat encodes");

    let mut dirent = [0u8; DirEntry::HEADER_LEN + 5];
    DirEntry {
        kind: FileKind::Directory,
        size: 0,
        allocated: 4096,
        modified: Time64::new(1_234_567_890, 987_654_321).expect("canonical"),
        // A non-trivial identity and count so the sweep also flips every
        // bit of the two fields the listing gained.
        id: tairix_abi::FileId {
            volume: [0x5a; 16],
            node: 0x0102_0304_0506_0708,
        },
        nlink: 3,
        name: b"inbox",
        content_gen: 0,
    }
    .encode_into(&mut dirent)
    .expect("a well-formed DirEntry encodes");

    for base in [stat.as_mut_slice(), dirent.as_mut_slice()] {
        each_bit_flipped(base, exercise);
    }
}

#[test]
fn structured_reply_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the untrusted `sysinfo` reply
    // decoder from a well-formed success frame (a zero status word followed by
    // a short payload). Bit-flipping the status word drives the success /
    // server-errno / fail-closed `OutOfRange` branches without ever panicking.
    let payload = [0x11u8, 0x22, 0x33, 0x44];
    let mut frame = vec![0u8; SYSINFO_REPLY_STATUS_LEN + payload.len()];
    let written = encode_reply_ok(&payload, &mut frame).expect("a well-formed reply frame encodes");
    assert_eq!(written, frame.len());

    each_bit_flipped(&mut frame, exercise);
}

/// A captured task's output reply, seeded and bit-flipped: a random input
/// rarely lands a success status word, so its length check is reached only
/// from a seed.
#[test]
fn structured_authorised_output_replies_with_corrupted_fields_never_panic() {
    let mut frame = [0u8; WINDOW_AUTHORISED_OUTPUT_REPLY_MAX];
    let len = encode_authorised_output_reply(&mut frame, Ok(b"wan.ipv4.method dhcp\n"));
    let base = &mut frame[..len];
    each_bit_flipped(base, exercise);
}

/// Every touch frame shape, seeded and bit-flipped a byte at a time: a
/// random input never lands the magic, so the field validation — surface,
/// buttons, count, each contact's flags and the zeroed slots past it — is
/// reached only from a seed.
#[test]
fn structured_touch_frames_with_corrupted_fields_never_panic() {
    let mut full = TouchFrame::new(
        u16::MAX,
        TouchSurface::Clickpad,
        TouchButtons::from_bits(TouchButtons::PRIMARY | TouchButtons::MIDDLE).expect("defined"),
        TouchExtent {
            width: 1_000,
            height: 650,
        },
    );
    for id in 0..u16::try_from(TOUCH_CONTACTS_MAX).expect("ten") {
        let contact = Contact::finger(id * 7, id * 6_000, u16::MAX - id);
        let contact = match id % 3 {
            0 => contact.lifted(),
            1 => Contact {
                kind: ContactKind::Palm,
                ..contact
            },
            _ => contact,
        };
        full.push(contact).expect("room for ten");
    }
    let mut one = TouchFrame::new(
        0,
        TouchSurface::Screen,
        TouchButtons::NONE,
        TouchExtent::default(),
    );
    one.push(Contact::finger(1, 2, 3)).expect("room for one");
    let empty = TouchFrame::new(
        3,
        TouchSurface::Touchpad,
        TouchButtons::NONE,
        TouchExtent::default(),
    );
    for seed in [full, one, empty] {
        let mut base = seed.stamped(u64::MAX, 1).to_le_bytes().to_vec();
        base.push(0);
        let len = TouchFrame::WIRE_LEN;
        each_bit_flipped(&mut base[..=len], |frame| {
            exercise(&frame[..len]);
            exercise(&frame[..len - 1]);
            exercise(frame);
        });
    }
}

/// Every elevation request, seeded and bit-flipped a byte at a time.
///
/// A random input never assembles a well-formed request — it would have to
/// land the version, the opcode, and three length-prefixed UTF-8 fields in
/// order — so the argument vector's decoder is reached only from a
/// structured seed. One seed per variant, plus a run at every one of the
/// vector's own bounds, is what stops the widest frame from having no
/// coverage at all.
#[test]
fn structured_elevate_requests_with_corrupted_fields_never_panic() {
    let arg = [b'a'; ELEVATE_MAX_ARGV_BYTES / ELEVATE_MAX_ARGS];
    let arg = std::str::from_utf8(&arg).expect("ascii");
    let widest = [arg; ELEVATE_MAX_ARGS];
    let one_change = ["os.loginType", "text"];
    let mut base = std::vec![0u8; ELEVATE_MAX_REQUEST + 1];
    for seed in [
        ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::NONE,
        },
        ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&one_change).expect("within bounds"),
        },
        ElevateRequest::Run {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&widest).expect("within bounds"),
        },
        ElevateRequest::Capture {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::NONE,
        },
        ElevateRequest::Capture {
            username: "root",
            password: Secret::new("hunter2"),
            program: "/System/Commands/configure.app/Run",
            argv: ElevateArgv::new(&widest).expect("within bounds"),
        },
        ElevateRequest::Launch {
            username: "root",
            password: Secret::new("hunter2"),
            program: tairix_abi::DATETIME_RUN_PATH,
        },
        ElevateRequest::LaunchWired {
            username: "root",
            password: Secret::new("hunter2"),
            program: tairix_abi::recorder_ipc::RECORDER_RUN_PATH,
        },
        ElevateRequest::Verify {
            password: Secret::new("hunter2"),
        },
        ElevateRequest::VerifyAccount {
            username: "ada",
            password: Secret::new("hunter2"),
        },
        ElevateRequest::Authorisers {
            program: tairix_abi::DATETIME_RUN_PATH,
            offset: 16,
        },
    ] {
        let len = seed
            .encode(&mut base)
            .expect("the max frame holds any request");
        each_bit_flipped(&mut base[..=len], |frame| {
            exercise(&frame[..len]);
            exercise(&frame[..len - 1]);
            exercise(frame);
        });
    }
}

/// Every elevation reply, seeded and bit-flipped a byte at a time.
///
/// The captured form is the only variable-length reply, and a random input
/// would have to land the status word *and* a length word agreeing with the
/// frame to reach its region decoder at all — so the seed is what covers
/// the length/region agreement the caller's safety rests on.
#[test]
fn structured_elevate_replies_with_corrupted_fields_never_panic() {
    let widest = [b'z'; ELEVATE_MAX_OUTPUT];
    let accounts = [
        tairix_abi::session_ipc::SessionAccount::new("Ada Lovelace", "ada", false)
            .expect("an account"),
        tairix_abi::session_ipc::SessionAccount::new("Root", "root", true).expect("an account"),
    ];
    let mut page = std::vec![0u8; tairix_abi::session_ipc::SESSION_MAX_REPLY];
    let page_len =
        tairix_abi::session_ipc::encode_account_page(&mut page, 2, 0, &accounts).expect("a page");
    let mut base = std::vec![0u8; ELEVATE_MAX_REPLY];
    for seed in [
        ElevateReply::Authorisers {
            own: true,
            page: &page[..page_len],
        },
        ElevateReply::Cooling {
            retry_after: tairix_abi::time::Duration64::from_secs(30),
        },
        ElevateReply::Completed { exit_code: 0 },
        ElevateReply::Verified,
        ElevateReply::Launched { pid: 4210 },
        ElevateReply::Wired(tairix_abi::elevate::WiredLaunch {
            instance: tairix_abi::ProcId::from_raw([7; tairix_abi::PROC_ID_LEN]),
            input: core::num::NonZeroU64::new(3).expect("non-zero"),
            output: core::num::NonZeroU64::new(4).expect("non-zero"),
        }),
        ElevateReply::Overran { exit_code: 1 },
        ElevateReply::Refused(tairix_abi::Errno::PermissionDenied),
        ElevateReply::Captured {
            exit_code: 0,
            output: b"",
        },
        ElevateReply::Captured {
            exit_code: 0,
            output: b"os.loginType graphical\nwan.ipv4.method dhcp\n",
        },
        ElevateReply::Captured {
            exit_code: 0,
            output: &widest,
        },
    ] {
        let len = seed
            .encode(&mut base)
            .expect("the max frame holds any reply");
        each_bit_flipped(&mut base[..len], |frame| {
            exercise(frame);
            exercise(&frame[..len - 1]);
        });
    }
}

/// Every `session-v1` frame without a variable body, seeded and bit-flipped:
/// a random input almost never carries one's magic, so the seeds are what
/// reach the decoders' field checks.
#[test]
fn structured_session_frames_with_corrupted_fields_never_panic() {
    let mut frames = std::vec::Vec::new();
    for request in [
        SessionRequest::Accounts { offset: 3 },
        SessionRequest::Background,
        SessionRequest::ZoneStore,
    ] {
        let mut buf = [0u8; SESSION_MAX_REQUEST];
        let len = request.encode(&mut buf).expect("encodes");
        frames.push(buf[..len].to_vec());
    }
    let mut reply = [0u8; SESSION_ZONE_STORE_LEN];
    encode_zone_store_reply(core::num::NonZeroU64::new(9), &mut reply).expect("encodes");
    frames.push(reply.to_vec());
    for mut frame in frames {
        each_bit_flipped(&mut frame, exercise);
    }
}

/// Every display-service frame — each request, each reply and the event —
/// seeded well formed and bit-flipped: the magic and the fixed widths would
/// otherwise starve the operand decoders of input that reaches them.
#[test]
fn structured_display_frames_with_corrupted_fields_never_panic() {
    let mut seeds: Vec<Vec<u8>> = display_request_seeds()
        .iter()
        .map(|request| request.to_le_bytes().to_vec())
        .collect();
    seeds.extend(display_reply_seeds());
    for mut seed in seeds {
        exercise(&seed);
        each_bit_flipped(&mut seed, exercise);
    }
}

fn buffer(raw: u32) -> BufferId {
    BufferId::new(raw).expect("a buffer id")
}

fn display_caps() -> (AccelCaps, CursorCaps) {
    (
        AccelCaps {
            max_layers: 4,
            max_width_px: 4096,
            max_height_px: 4096,
            per_layer_opacity: true,
            hw_scaling: true,
            band_free_blend: true,
        },
        CursorCaps {
            max_width_px: 64,
            max_height_px: 64,
        },
    )
}

/// One well-formed seed per display-service request.
fn display_request_seeds() -> [DisplayRequest; 14] {
    let rect = DamageRect {
        x: 4,
        y: 8,
        width_px: 16,
        height_px: 32,
    };
    let layer = AccelLayer {
        buffer: buffer(3),
        src: rect,
        dst_x: -2,
        dst_y: 5,
        dst_width_px: 32,
        dst_height_px: 64,
        opacity: 128,
        opaque: false,
    };
    [
        DisplayRequest::Query { seat_id: 1 },
        DisplayRequest::Configure {
            seat_id: 1,
            width_px: 640,
            height_px: 480,
            format: DisplayFormat::Bgra8888,
            events_port: 0x9047_0001,
        },
        DisplayRequest::QueryStats,
        DisplayRequest::Present {
            seat_id: 1,
            buffer: buffer(1),
            damage: DamageList::new(&[rect]).expect("one rectangle"),
        },
        DisplayRequest::SetPower {
            seat_id: 1,
            power: DisplayPower::Off,
        },
        DisplayRequest::QueryPlanes { seat_id: 1 },
        DisplayRequest::AllocBuffer {
            seat_id: 1,
            width_px: 64,
            height_px: 64,
        },
        DisplayRequest::LendFrames { seat_id: 1 },
        DisplayRequest::FreeBuffer {
            seat_id: 1,
            buffer: buffer(2),
        },
        DisplayRequest::PresentLayers {
            seat_id: 1,
            layers: LayerList::new(&[layer, layer]).expect("two layers"),
        },
        DisplayRequest::PresentLayers {
            seat_id: 1,
            layers: LayerList::new(&[]).expect("no layer"),
        },
        DisplayRequest::SetCursor {
            seat_id: 1,
            buffer: buffer(4),
            hot_x: 1,
            hot_y: 2,
        },
        DisplayRequest::MoveCursor {
            seat_id: 1,
            x: -3,
            y: 9,
        },
        DisplayRequest::HideCursor { seat_id: 1 },
    ]
}

/// One well-formed seed per display-service reply, and the event.
fn display_reply_seeds() -> Vec<Vec<u8>> {
    let (caps, cursor) = display_caps();
    let grantor = tairix_abi::ProcId::from_bytes(&[9u8; 16]).expect("an instance");
    let grant = BufferGrant {
        buffer: buffer(1),
        grant: 0x41,
    };
    let mode = DisplayMode {
        width_px: 640,
        height_px: 480,
        stride_bytes: 2560,
        format: DisplayFormat::Bgra8888,
    };
    let stats = DisplayStats {
        seat_id: 1,
        busy_ns: 5,
        idle_ns: 9,
        engine_load: true,
        device: DisplayDeviceReport {
            mem_resident_bytes: 1 << 20,
            mem_total_bytes: 1 << 24,
            accel: Some(caps),
            cursor: Some(cursor),
        },
        mode: Some(mode),
        clock: Some(ClockRate {
            hz: 200_000_000,
            max_hz: 500_000_000,
        }),
    };
    std::vec![
        encode_mode_reply(Ok(Some(OutputMode {
            mode,
            refresh: RefreshRate::from_mhz(59_940),
        })))
        .to_vec(),
        encode_configure_reply(Ok(
            ConfiguredFrames::new(2560, grantor, &[grant, grant]).expect("two frames")
        ))
        .to_vec(),
        encode_buffer_reply(Ok(GrantedBuffer {
            grant,
            stride_bytes: 256,
            grantor,
        }))
        .to_vec(),
        encode_lent_reply(Ok(LentFrames {
            stride_bytes: 2560,
            grantor,
            frames: [LentFrame {
                grant,
                region: 0x9_0000_0001,
            }; LENT_FRAMES],
        }))
        .to_vec(),
        encode_present_reply(Ok(PresentReply {
            presented: Presented::Queued,
            seq: 7,
            at_ns: 1_000_000,
        }))
        .to_vec(),
        encode_planes_reply(Ok(Planes {
            accel: Some(caps),
            cursor: Some(cursor),
            lends: true,
        }))
        .to_vec(),
        encode_stats_reply(Ok(stats)).to_vec(),
        DisplayEvent::Presented {
            seq: 7,
            at_ns: 1_000_000,
        }
        .to_le_bytes()
        .to_vec(),
    ]
}

/// Every window-channel operation, seeded and bit-flipped at its own frame
/// length as well as one byte either side of it.
///
/// A request is framed to its operation's own length and decoded only at
/// exactly that length, so a random-length input is refused on length before
/// it reaches any operand. Structured seeds are therefore what actually
/// exercises the operand decoders, and one per operation is what stops an
/// operation from having no coverage at all.
#[test]
fn structured_window_requests_with_corrupted_fields_never_panic() {
    let mut base = std::vec![0u8; WindowRequest::MAX_WIRE_LEN + 1];
    for seed in window_request_seeds() {
        let len = seed
            .encode(&mut base)
            .expect("the max frame holds any request");
        each_bit_flipped(&mut base[..=len], |frame| {
            exercise(&frame[..len]);
            exercise(&frame[..len - 1]);
            exercise(frame);
        });
    }
}

/// A resize onto frames of the window's own size, and an interim one carrying a
/// view: a 896 × 600 picture over the top of a 640 × 480 window.
fn resize_seeds() -> [WindowRequest; 2] {
    let plain = WindowRequest::Resize {
        window_id: 3,
        shm_handle: 11,
        frame_count: 2,
        width_px: 640,
        height_px: 480,
        stride_bytes: 2560,
        format: DisplayFormat::Bgra8888,
        view: None,
        interim: false,
    };
    let viewed = WindowRequest::Resize {
        window_id: 3,
        shm_handle: 11,
        frame_count: 2,
        width_px: 640,
        height_px: 480,
        stride_bytes: 3584,
        format: DisplayFormat::Rgba8888,
        view: Some(WindowView {
            width_px: 896,
            height_px: 600,
            placement: DamageRect {
                x: 0,
                y: 0,
                width_px: 640,
                height_px: 428,
            },
            filter: ViewFilter::Sharp,
        }),
        interim: true,
    };
    [plain, viewed]
}

/// One well-formed seed per window-channel operation, including the narrowest
/// and widest form of each variable-width one.
///
/// A `Vec` rather than an array: a `WindowRequest` carries a whole menu
/// inline, so a dozen of them is more than belongs on a stack frame.
fn window_request_seeds() -> std::vec::Vec<WindowRequest> {
    let mut seeds = std::vec![
        WindowRequest::Create {
            window_id: tairix_abi::window_ipc::object_id(4, 1),
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 2,
            width_px: 640,
            height_px: 480,
            stride_bytes: 2560,
            format: DisplayFormat::Bgra8888,
            title: WindowTitle::new("Documents").expect("a valid title"),
            sizing: WindowSizing::Resizable {
                min_width_px: 320,
                min_height_px: 240,
                max_width_px: 1920,
                max_height_px: 1080,
            },
        },
        WindowRequest::SetSizing {
            window_id: 3,
            sizing: WindowSizing::Resizable {
                min_width_px: 320,
                min_height_px: 240,
                max_width_px: 1920,
                max_height_px: 1080,
            },
        },
        WindowRequest::Present {
            window_id: 3,
            frame_index: 1,
            serial: 5,
            damage: DamageList::new(&[
                DamageRect {
                    x: 4,
                    y: 8,
                    width_px: 16,
                    height_px: 32,
                },
                DamageRect {
                    x: 40,
                    y: 8,
                    width_px: 2,
                    height_px: 2,
                },
            ])
            .expect("two rectangles"),
        },
        WindowRequest::Close { window_id: 3 },
        WindowRequest::PickFile {
            window_id: 3,
            purpose: PickPurpose::Open,
        },
        WindowRequest::PickFile {
            window_id: 3,
            purpose: PickPurpose::Subtree,
        },
        WindowRequest::SetCursor {
            window_id: 3,
            shape: CursorShape::Text,
        },
        WindowRequest::SetClipboard {
            window_id: 3,
            shm_handle: 7,
            len: 64,
            kind: ClipboardKind::Text,
        },
        WindowRequest::GetClipboard {
            window_id: 3,
            shm_handle: 7,
        },
        WindowRequest::SetTitle {
            window_id: 3,
            title: WindowTitle::new("Inbox").expect("a valid title"),
        },
        WindowRequest::SetBackdropBlur {
            window_id: 5,
            radius_px: 8,
        },
    ];
    seeds.extend(window_request_transient_seeds());
    seeds.extend(window_request_desktop_seeds());
    seeds.extend(window_request_text_seeds());
    seeds.extend(window_request_file_seeds());
    seeds.extend(begin_drag_seeds());
    seeds.extend(drop_landing_seeds());
    seeds.extend(window_request_riscos_seeds());
    seeds.extend(window_request_hosted_seeds());
    seeds.extend(window_request_alert_seeds());
    seeds.extend(resize_seeds());
    seeds
}

/// The seeds of the requests that hang a surface from one of the caller's
/// windows: a popup, a fixed tool window carried by a held press and a
/// resizable one, an owner-modal dialog, a framed attached window, and one
/// attached to the desktop.
fn window_request_transient_seeds() -> std::vec::Vec<WindowRequest> {
    std::vec![
        WindowRequest::CreatePopup {
            window_id: tairix_abi::window_ipc::object_id(4, 2),
            parent_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 120,
            height_px: 80,
            stride_bytes: 480,
            format: DisplayFormat::Bgra8888,
            offset_x: -12,
            offset_y: 24,
        },
        WindowRequest::CreateTool {
            window_id: tairix_abi::window_ipc::object_id(4, 3),
            parent_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 120,
            height_px: 80,
            stride_bytes: 480,
            format: DisplayFormat::Bgra8888,
            offset_x: -12,
            offset_y: 24,
            carry: Some(40),
            title: WindowTitle::new("Tools").expect("a valid title"),
            sizing: WindowSizing::Fixed,
        },
        WindowRequest::CreateTool {
            window_id: tairix_abi::window_ipc::object_id(4, 4),
            parent_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 120,
            height_px: 80,
            stride_bytes: 480,
            format: DisplayFormat::Bgra8888,
            offset_x: -12,
            offset_y: 24,
            carry: None,
            title: WindowTitle::new("Palette").expect("a valid title"),
            sizing: WindowSizing::Resizable {
                min_width_px: 52,
                min_height_px: 66,
                max_width_px: 422,
                max_height_px: 422,
            },
        },
        WindowRequest::CreateDialog {
            window_id: tairix_abi::window_ipc::object_id(4, 5),
            owner_window_id: 3,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 120,
            height_px: 80,
            stride_bytes: 480,
            format: DisplayFormat::Bgra8888,
            modality: tairix_abi::window_ipc::DialogModality::OwnerModal,
            title: WindowTitle::new("Scale").expect("a valid title"),
        },
        WindowRequest::CreateAttached {
            window_id: tairix_abi::window_ipc::object_id(4, 6),
            on: tairix_abi::window_ipc::AttachedOn::Window(3),
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 120,
            height_px: 20,
            stride_bytes: 480,
            format: DisplayFormat::Bgra8888,
            offset_x: 0,
            offset_y: -20,
            framed: true,
        },
        WindowRequest::CreateAttached {
            window_id: tairix_abi::window_ipc::object_id(4, 7),
            on: tairix_abi::window_ipc::AttachedOn::Desktop,
            shm_handle: 7,
            event_endpoint: 0x900d,
            frame_count: 1,
            width_px: 160,
            height_px: 48,
            stride_bytes: 640,
            format: DisplayFormat::Bgra8888,
            offset_x: 300,
            offset_y: 700,
            framed: false,
        },
    ]
}

/// The seeds of the requests the desktop answers for itself rather than for a
/// window's surface: its queries, the lock, and the choosers' previews.
fn window_request_desktop_seeds() -> std::vec::Vec<WindowRequest> {
    std::vec![
        WindowRequest::PlaceWindow {
            window_id: 3,
            x: 120,
            y: -8,
        },
        WindowRequest::MoveWindow {
            window_id: 3,
            dx: -12,
            dy: 34,
        },
        WindowRequest::RestackWindow {
            window_id: 3,
            anchor: 5,
            place: tairix_abi::window_ipc::StackPlace::Behind,
        },
        WindowRequest::SetScrollBars {
            window_id: 3,
            bars: tairix_abi::window_ipc::ScrollBars {
                place: tairix_abi::window_ipc::ScrollBarPlace::Beside,
                vertical: Some(tairix_abi::window_ipc::ScrollSpan {
                    content: 900,
                    offset: 40,
                    line: 16,
                }),
                horizontal: None,
                repeats: true,
            },
        },
        WindowRequest::SetFurniture {
            window_id: 3,
            furniture: tairix_abi::window_ipc::WindowFurniture {
                closes: false,
                minimizes: true,
                titled: false,
            },
        },
        WindowRequest::PlaceAttached {
            window_id: 6,
            offset_x: -4,
            offset_y: 30,
        },
        WindowRequest::QueryWallpapers { from: 7 },
        WindowRequest::QueryCursorSets,
        WindowRequest::QueryNotifySources,
        WindowRequest::LockScreen,
        WindowRequest::TakeZoneStore,
        WindowRequest::RequestDocumentsFolder,
        WindowRequest::RenderPreview {
            window_id: 3,
            shm_handle: 11,
            subject: PreviewSubject::Wallpaper(5),
            width: 144,
            height: 81,
        },
        WindowRequest::RenderPreview {
            window_id: 3,
            shm_handle: 11,
            subject: PreviewSubject::Screensaver(6),
            width: 288,
            height: 162,
        },
        WindowRequest::PreviewScreensaver {
            document: PinboardDocument::new(
                "screensaver.saver = os.tairix.saver.life\nsaver.os.tairix.saver.life.cells = small\n",
            )
            .expect("a valid document"),
        },
    ]
}

/// Every step of a drop: an item begun under a name, so a flip lands on its
/// length prefix, an item done, and the end.
fn drop_landing_seeds() -> [WindowRequest; 3] {
    [
        WindowRequest::DropLanding {
            window_id: 3,
            serial: 9,
            step: LandingStep::Making {
                item: 2,
                name: LandingName::new("notes.txt").expect("a valid name"),
            },
        },
        WindowRequest::DropLanding {
            window_id: 3,
            serial: 9,
            step: LandingStep::Made {
                item: 2,
                outcome: LandingOutcome::Replaced,
            },
        },
        WindowRequest::DropLanding {
            window_id: 3,
            serial: 9,
            step: LandingStep::Ended,
        },
    ]
}

/// Drags of one item and of several, a picture placed and one placed nowhere,
/// one hiding an ending, and one carrying own pictures — a bundle stamped and
/// not, a RISC OS application — so a flip lands on each count, flag, place, id
/// length, hidden-ending byte, source, path and stamp byte.
fn begin_drag_seeds() -> [WindowRequest; 4] {
    [
        WindowRequest::BeginDrag {
            window_id: 3,
            items: DragItems::new(
                DocumentName::new("notes.txt").expect("a valid name"),
                2,
                false,
                [
                    drag_picture("text", Some((-20, 12))),
                    drag_picture("folder", None),
                ],
            )
            .expect("two items"),
        },
        WindowRequest::BeginDrag {
            window_id: 3,
            items: DragItems::new(
                DocumentName::new("Prog").expect("a valid name"),
                1,
                true,
                [drag_picture("file", Some((0, 0)))],
            )
            .expect("one openable file")
            .with_filetype(tairix_abi::fs::Filetype::new(0xFFB)),
        },
        WindowRequest::BeginDrag {
            window_id: 3,
            items: DragItems::new(
                DocumentName::new("Sprites,ff9").expect("a valid name"),
                40,
                false,
                [
                    drag_picture("image-sprite", Some((i32::MIN, i32::MAX))),
                    drag_picture("image-png", None),
                    drag_picture("folder", Some((300, -4))),
                    drag_picture("application", None),
                ],
            )
            .and_then(|items| items.with_hidden_ending(4))
            .expect("forty items"),
        },
        WindowRequest::BeginDrag {
            window_id: 3,
            items: DragItems::new(
                DocumentName::new("Editor.app").expect("a valid name"),
                4,
                false,
                [
                    own_drag_picture(
                        ("app-bundle", Some((6, -6))),
                        DragOwnSource::Bundle,
                        "/Users/ann/Desktop/Editor.app",
                        Some(fuzz_stamp()),
                    ),
                    own_drag_picture(
                        ("app-bundle", None),
                        DragOwnSource::Bundle,
                        "/System/Commands/ls.app",
                        None,
                    ),
                    own_drag_picture(
                        ("folder", Some((40, 2))),
                        DragOwnSource::RiscOsApplication,
                        "/Storage/disc/!Edit",
                        Some(fuzz_stamp()),
                    ),
                    drag_picture("text", None),
                ],
            )
            .and_then(|items| items.with_hidden_ending(4))
            .expect("two bundles, a RISC OS application and a file"),
        },
    ]
}

/// The seeds a file another application drags over a window asks with: its
/// type read, the answer, and the hand-over of a placed drop.
fn window_request_file_seeds() -> [WindowRequest; 3] {
    [
        WindowRequest::OfferedFile {
            window_id: 3,
            serial: 9,
        },
        WindowRequest::FileOfferAnswer {
            window_id: 3,
            serial: 9,
            places: true,
        },
        WindowRequest::PlaceDropped {
            window_id: 3,
            name: DocumentName::new("map.png").expect("a valid name"),
            grant: core::num::NonZeroU64::new(0x52).expect("a grant"),
        },
    ]
}

/// Every chain request in its slot form, a given child of each kind, and an
/// owner's end of its own chain.
fn chain_request_seeds() -> std::vec::Vec<WindowRequest> {
    std::vec![
        WindowRequest::OpenMenu {
            anchor: MenuAnchor::Slot {
                slot_id: 0x0003_0000_0001,
            },
            open_id: tairix_abi::window_ipc::object_id(4, 6),
            menu: fuzz_menu(AppMenu::titled(
                AppMenuLabel::new("SciCalc").expect("a valid title"),
            )),
        },
        WindowRequest::RestateMenu {
            owner: MenuOwner::Slot(0x0003_0000_0001),
            open_id: tairix_abi::window_ipc::object_id(4, 6),
            revision: 2,
            menu: fuzz_menu(AppMenu::EMPTY),
        },
        WindowRequest::TakeMenuText {
            owner: MenuOwner::Slot(0x0003_0000_0001),
            open_id: 11,
        },
        WindowRequest::GiveMenuChild {
            owner: MenuOwner::Window(3),
            open_id: 11,
            item: AppMenuItemId::new(1).expect("a valid id"),
            child: tairix_abi::window_ipc::MenuChild::Rows(fuzz_menu(AppMenu::titled(
                AppMenuLabel::new("Sub").expect("a valid title"),
            ))),
        },
        WindowRequest::GiveMenuChild {
            owner: MenuOwner::Slot(0x0003_0000_0001),
            open_id: 11,
            item: AppMenuItemId::new(1).expect("a valid id"),
            child: tairix_abi::window_ipc::MenuChild::Window(7),
        },
        WindowRequest::EndMenu {
            owner: MenuOwner::Window(3),
            open_id: 11,
        },
        WindowRequest::EndMenu {
            owner: MenuOwner::Slot(0x0003_0000_0001),
            open_id: 11,
        },
    ]
}

/// The seeds carrying variable-width text — a menu, a hand-over path, a
/// tooltip — in their narrowest and widest forms, so a flip lands on each
/// length prefix.
fn window_request_text_seeds() -> std::vec::Vec<WindowRequest> {
    std::vec![
        WindowRequest::PickFile {
            window_id: 3,
            purpose: PickPurpose::Save {
                suggested: DocumentName::new("notes.txt").expect("a valid name"),
                formats: SaveFormats::ANY,
            },
        },
        WindowRequest::PickFile {
            window_id: 3,
            purpose: PickPurpose::Save {
                suggested: DocumentName::new("Sprites,ff9").expect("a valid name"),
                formats: fuzz_formats(),
            },
        },
        WindowRequest::TakePickedName { window_id: 3 },
        WindowRequest::TakeDropTarget { window_id: 3 },
        WindowRequest::DragVerdict {
            window_id: 3,
            serial: 9,
            verdict: Some(DropOperation::Copy),
        },
        WindowRequest::QueryDragSpot {
            window_id: 3,
            serial: 9,
        },
        WindowRequest::SaveOfferAnswer {
            window_id: 3,
            serial: 9,
            accepts: true,
        },
        WindowRequest::SaveInto {
            window_id: 3,
            serial: 9,
            location: 0x51,
        },
        WindowRequest::SaveInto {
            window_id: 3,
            serial: 9,
            location: 0,
        },
        WindowRequest::OpenMenu {
            anchor: MenuAnchor::Window {
                window_id: 3,
                region: WindowRegion::new(-12, 40, 96, 20).expect("a representable anchor")
            },
            open_id: tairix_abi::window_ipc::object_id(4, 6),
            menu: fuzz_menu(AppMenu::titled(
                AppMenuLabel::new("Edit").expect("a valid title"),
            )),
        },
        WindowRequest::RestateMenu {
            owner: MenuOwner::Window(3),
            open_id: tairix_abi::window_ipc::object_id(4, 6),
            revision: 2,
            menu: fuzz_menu(AppMenu::titled(
                AppMenuLabel::new("Edit").expect("a valid title"),
            )),
        },
        WindowRequest::TakeOpenTarget,
        WindowRequest::OpenTargetsTaken,
        WindowRequest::TakeMenuText {
            owner: MenuOwner::Window(3),
            open_id: 11,
        },
        WindowRequest::TakeAppBarText {
            item: AppMenuItemId::new(3).expect("a valid id"),
            revision: 2,
        },
        // Every hand-over shape: a bare launch, one carrying a document, so a
        // flip lands on the grant handle too, and one naming a pane.
        WindowRequest::HandOverLaunch {
            run_path: BundleRunPath::new("/System/Applications/view.app/Run")
                .expect("a valid bundle path"),
            target: HandOverTarget::Bare,
        },
        WindowRequest::HandOverLaunch {
            run_path: BundleRunPath::new("/System/Applications/view.app/Run")
                .expect("a valid bundle path"),
            target: HandOverTarget::Document(HandOverDocument {
                name: DocumentName::new("holiday.png").expect("a valid name"),
                grant: core::num::NonZeroU64::new(9).expect("a handle"),
                writable: true,
            }),
        },
        WindowRequest::HandOverLaunch {
            run_path: BundleRunPath::new("/System/Components/Settings.app/Run")
                .expect("a valid bundle path"),
            target: HandOverTarget::Pane(PaneName::new("files").expect("a pane")),
        },
        // Both tooltip shapes: one carrying text, and the empty one that
        // withdraws a declaration.
        WindowRequest::SetTooltip {
            window_id: 3,
            region: WindowRegion::new(-12, 40, 96, 20).expect("a representable region"),
            text: TooltipText::new("Copy the selection").expect("a valid tip"),
        },
        WindowRequest::SetTooltip {
            window_id: 3,
            region: WindowRegion::new(0, 0, 0, 0).expect("the point case"),
            text: TooltipText::new("").expect("empty withdraws"),
        },
        WindowRequest::Connect,
    ]
}

/// The RISC OS operations: an application folder and a registered document
/// handed over, then the registry's query, sighting and choices kept.
fn window_request_riscos_seeds() -> std::vec::Vec<WindowRequest> {
    let bridge = || {
        BundleRunPath::new("/System/Applications/TAIRiXBridge.app/Run")
            .expect("a valid bundle path")
    };
    let key = core::num::NonZeroU32::new(5).expect("a key");
    std::vec![
        WindowRequest::HandOverLaunch {
            run_path: bridge(),
            target: HandOverTarget::Application(HandOverApplication {
                name: ApplicationName::new("!Edit").expect("a valid name"),
                grant: core::num::NonZeroU64::new(9).expect("a handle"),
                writable: true,
            }),
        },
        WindowRequest::HandOverLaunch {
            run_path: bridge(),
            target: HandOverTarget::RegisteredDocument {
                document: HandOverDocument {
                    name: DocumentName::new("Letter,fff").expect("a valid name"),
                    grant: core::num::NonZeroU64::new(9).expect("a handle"),
                    writable: false,
                },
                application: key,
            },
        },
        WindowRequest::QueryRiscOsApplications {
            filetype: tairix_abi::fs::Filetype::from_low_bits(0xFFF),
        },
        WindowRequest::RiscOsApplicationSeen { location: 7 },
        WindowRequest::RememberRiscOsChoices {
            application: key,
            change: RiscOsChoicesChange {
                profile: Some(RiscOsProfile::Bits32),
                machine_mode: Some(RiscOsMachineMode::On(RiscOsMachine::Archimedes)),
                colours: None,
            },
        },
        WindowRequest::RememberRiscOsChoices {
            application: key,
            change: RiscOsChoicesChange {
                profile: None,
                machine_mode: Some(RiscOsMachineMode::Off),
                colours: None,
            },
        },
    ]
}

/// The hosted-slot operations: the smallest and the largest picture, a
/// window shown under a slot and under its host's own, and a withdrawal;
/// then every chain request, which a host's slot menus are made of.
fn window_request_hosted_seeds() -> std::vec::Vec<WindowRequest> {
    let slot = |side: u32| {
        WindowRequest::SetHostedSlot(tairix_abi::window_ipc::HostedSlot {
            slot_id: tairix_abi::window_ipc::object_id(4, 9),
            event_endpoint: 0x900d,
            label: WindowTitle::new("SciCalc").expect("a valid label"),
            picture: tairix_abi::window_ipc::HostedPicture {
                shm_handle: 7,
                width_px: side,
                height_px: side,
                stride_bytes: side * 4,
                format: DisplayFormat::Bgra8888,
            },
            place: 1,
            revision: 3,
        })
    };
    std::vec![
        slot(1),
        slot(tairix_abi::window_ipc::HOSTED_SLOT_PICTURE_MAX_SIDE),
        WindowRequest::SetWindowSlot {
            window_id: 3,
            slot_id: tairix_abi::window_ipc::object_id(4, 9),
        },
        WindowRequest::SetWindowSlot {
            window_id: 3,
            slot_id: 0,
        },
        WindowRequest::RemoveHostedSlot {
            slot_id: tairix_abi::window_ipc::object_id(4, 9),
        },
        WindowRequest::DropHostedDrag { window_id: 3 },
    ]
    .into_iter()
    .chain(carried_drag_seeds())
    .chain(chain_request_seeds())
    .collect()
}

/// A guest's drag carried with each look there is, the last of the largest
/// picture.
fn carried_drag_seeds() -> impl Iterator<Item = WindowRequest> {
    use tairix_abi::window_ipc::{
        DragArea, DragFollow, DragSpot, HostedDrag, HostedDragLook, HostedPicture,
        HOSTED_DRAG_PICTURE_MAX_SIDE,
    };
    let within = Some(DragArea {
        left: -4,
        top: 0,
        right: 640,
        bottom: 480,
    });
    [
        HostedDragLook::Unseen,
        HostedDragLook::Band { within: None },
        HostedDragLook::Band { within },
        HostedDragLook::Picture(HostedPicture {
            shm_handle: 7,
            width_px: HOSTED_DRAG_PICTURE_MAX_SIDE,
            height_px: HOSTED_DRAG_PICTURE_MAX_SIDE,
            stride_bytes: HOSTED_DRAG_PICTURE_MAX_SIDE * 4,
            format: DisplayFormat::Bgra8888,
        }),
    ]
    .into_iter()
    .map(|look| {
        WindowRequest::CarryHostedDrag(HostedDrag {
            window_id: 3,
            from: DragSpot { x: 12, y: 34 },
            corners: [DragSpot { x: 2, y: 4 }, DragSpot { x: 52, y: 64 }],
            follow: DragFollow::Second,
            bounds: DragArea::EVERYWHERE,
            look,
        })
    })
}

/// The alert operations: the narrowest open, the widest of four answers with a
/// multi-line detail, and a withdrawal.
fn window_request_alert_seeds() -> std::vec::Vec<WindowRequest> {
    std::vec![
        WindowRequest::OpenAlert {
            alert_id: tairix_abi::window_ipc::object_id(4, 7),
            event_endpoint: tairix_abi::window_ipc::event_endpoint_for(9),
            owner_window_id: 0,
            alert: AlertSpec::new(
                AlertSeverity::Information,
                "Nothing to see",
                "",
                &[AlertButton::new("OK", AlertButtonRole::Default).expect("a valid label")],
            )
            .expect("the narrowest alert"),
        },
        WindowRequest::OpenAlert {
            alert_id: tairix_abi::window_ipc::object_id(4, 8),
            event_endpoint: tairix_abi::window_ipc::event_endpoint_for(9),
            owner_window_id: 3,
            alert: AlertSpec::new(
                AlertSeverity::Question,
                "Replace \u{201c}notes.txt\u{201d}?",
                "A file of that name is already here.\nReplacing it loses its content.",
                &[
                    AlertButton::new("Cancel", AlertButtonRole::Cancel).expect("a valid label"),
                    AlertButton::new("Keep Both", AlertButtonRole::Plain).expect("a valid label"),
                    AlertButton::new("Delete", AlertButtonRole::Destructive)
                        .expect("a valid label"),
                    AlertButton::new("Replace", AlertButtonRole::Default).expect("a valid label"),
                ],
            )
            .expect("a four-answer alert"),
        },
        WindowRequest::CloseAlert { alert_id: 5 },
        WindowRequest::Authorise {
            window_id: core::num::NonZeroU64::new(3),
            task: SystemTask::Configure(
                tairix_abi::elevate::ElevateWords::new(&["os.loginType", "text"])
                    .expect("within bounds"),
            ),
        },
        WindowRequest::Authorise {
            window_id: core::num::NonZeroU64::new(3),
            task: SystemTask::ShowAccounts,
        },
        WindowRequest::Authorise {
            window_id: None,
            task: SystemTask::Eject(
                tairix_abi::elevate::ElevateWords::new(&[
                    "id::07070707-0707-0707-0707-070707070707/",
                    "usb1",
                ])
                .expect("within bounds"),
            ),
        },
        WindowRequest::Authorise {
            window_id: core::num::NonZeroU64::new(3),
            task: SystemTask::Retitle(
                tairix_abi::elevate::ElevateWords::new(&[
                    "id::07070707-0707-0707-0707-070707070707/",
                    "HOLIDAY",
                    "usb1",
                ])
                .expect("within bounds"),
            ),
        },
        WindowRequest::TakeAuthorisedOutput {
            window_id: core::num::NonZeroU64::new(3),
        },
    ]
}

/// A dragged item's picture of the class `asset`, standing `from` the press.
fn drag_picture(asset: &str, from: Option<(i32, i32)>) -> DragPicture {
    DragPicture {
        icon: IconAsset::new(asset).expect("a valid asset id"),
        from,
        own: None,
    }
}

/// [`drag_picture`], carrying the item's own picture read from `path` as
/// `source` says, listed at `stamp`.
fn own_drag_picture(
    (asset, from): (&str, Option<(i32, i32)>),
    source: DragOwnSource,
    path: &str,
    stamp: Option<tairix_abi::fs::DocumentStamp>,
) -> DragPicture {
    DragPicture {
        own: Some(DragOwnIcon::new(source, path, stamp).expect("an own picture")),
        ..drag_picture(asset, from)
    }
}

/// A version of a file its listing named, every field set.
fn fuzz_stamp() -> tairix_abi::fs::DocumentStamp {
    tairix_abi::fs::DocumentStamp {
        size: 4096,
        modified: Time64::new(1_700_000_000, 5).expect("canonical"),
        id: tairix_abi::fs::FileId {
            volume: [0x5A; 16],
            node: 42,
        },
        content_gen: 9,
    }
}

/// A format typed by an extension and one by its file type alone, the second
/// current, so a flip lands on each count, flag, file type, length and
/// extension byte.
fn fuzz_formats() -> SaveFormats {
    let mut formats = SaveFormats::ANY;
    let mut png = SaveFormat::new(tairix_abi::fs::Filetype::new(0xB60));
    png.push_extension(".png").expect("an extension");
    png.push_extension(".apng").expect("an extension");
    formats.push(png, false).expect("a format");
    let sprite = SaveFormat::new(tairix_abi::fs::Filetype::new(0xFF9));
    formats.push(sprite, true).expect("a format");
    formats
}

/// A row that both acts and opens a desktop-drawn field opening with its stem
/// selected, so a flip lands on the entry id, on the field's own text length
/// and on its selection.
fn rename_row() -> AppMenuRow {
    AppMenuRow::Item(
        AppMenuItem::new(
            AppMenuItemId::new(4).expect("a valid id"),
            AppMenuLabel::new("Rename").expect("a valid label"),
            AppMenuSymbol::Rename,
        )
        .with_entry(
            AppMenuEntry::new(
                AppMenuItemId::new(90).expect("a valid id"),
                AppMenuEntryText::new("report.txt").expect("a valid name"),
            )
            .with_selection(0..6)
            .expect("the stem lies on the name's boundaries"),
        ),
    )
}

/// The rich menu both structured menu seeds carry, appended to `menu`: every
/// row kind, a chain nested two deep, and every marking a row states.
///
/// One builder for the declaration and the open, so a bit-flip lands on the
/// same shapes whichever operation carries them.
fn fuzz_menu(mut menu: AppMenu) -> AppMenu {
    menu.push(AppMenuRow::Submenu {
        label: AppMenuLabel::new("Display").expect("a valid label"),
        enabled: true,
        symbol: AppMenuSymbol::Display,
        reason: AppMenuReason::EMPTY,
    })
    .expect("room for a submenu");
    menu.push_under(
        AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("a valid id"),
                AppMenuLabel::new("Full screen").expect("a valid label"),
                AppMenuSymbol::ZoomFit,
            )
            .with_mark(AppMenuMark::Check)
            .with_shortcut(AppMenuShortcut::new("Ctrl F").expect("a valid caption"))
            .repeatable(),
        ),
        0,
    )
    .expect("room inside it");
    // A submenu inside a submenu, so a flip lands on a parent index that
    // names a plate two deep as readily as on one that names the root.
    menu.push_under(
        AppMenuRow::Submenu {
            label: AppMenuLabel::new("Colour").expect("a valid label"),
            enabled: true,
            symbol: AppMenuSymbol::Colours,
            reason: AppMenuReason::EMPTY,
        },
        0,
    )
    .expect("room for a nested submenu");
    menu.push_under(
        AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(3).expect("a valid id"),
                AppMenuLabel::new("Green").expect("a valid label"),
                AppMenuSymbol::ColourPrimary,
            )
            .disabled()
            .with_reason(AppMenuReason::new("No colour profile").expect("a valid reason")),
        ),
        2,
    )
    .expect("room inside the nested submenu");
    menu.push(AppMenuRow::Separator).expect("a separator");
    menu.push(AppMenuRow::Info).expect("an Info row");
    menu.push(AppMenuRow::Item(
        AppMenuItem::new(
            AppMenuItemId::new(2).expect("a valid id"),
            AppMenuLabel::new("Quit").expect("a valid label"),
            AppMenuSymbol::Quit,
        )
        .with_role(AppMenuRole::Destructive),
    ))
    .expect("room for Quit");
    menu.push(rename_row()).expect("room for the rename row");
    // A chooseable row that is *also* a plate's parent, with a child naming
    // the bundle its icon comes from: the two shapes a submenu-as-relationship
    // introduces.
    menu.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(5).expect("a valid id"),
        AppMenuLabel::new("Open With\u{2026}").expect("a valid label"),
        AppMenuSymbol::OpenWith,
    )))
    .expect("room for the chooser row");
    let chooser = menu.len() - 1;
    menu.push_under(
        AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(6).expect("a valid id"),
                AppMenuLabel::new("View").expect("a valid label"),
                AppMenuSymbol::Application,
            )
            .with_icon_bundle(
                IconPath::new("/System/Applications/view.app").expect("a valid path"),
            ),
        ),
        chooser,
    )
    .expect("a candidate under it");
    // A row naming a class picture rather than a bundle: the asset flag and
    // its own bound.
    menu.push(AppMenuRow::Item(
        AppMenuItem::new(
            AppMenuItemId::new(7).expect("a valid id"),
            AppMenuLabel::new("Backup").expect("a valid label"),
            AppMenuSymbol::Drive,
        )
        .with_icon_asset(IconAsset::new("disk-usb").expect("a valid asset id")),
    ))
    .expect("room for the volume row");
    // A row stating no function whose child its owner gives as it is
    // reached: a hosted environment's.
    menu.push(AppMenuRow::Item(
        AppMenuItem::unstated(
            AppMenuItemId::new(12).expect("a valid id"),
            AppMenuLabel::new("Info").expect("a valid label"),
        )
        .giving_its_child(),
    ))
    .expect("room for the guest's row");
    menu
}

/// Well-formed window events, each a frame for a bit-flip to land on.
fn seeded_window_events() -> Vec<[u8; WindowEvent::WIRE_LEN]> {
    let mut events = std::vec![
        WindowEvent::AppBarDefault.to_le_bytes(),
        WindowEvent::AppBarMenu {
            item: AppMenuItemId::new(7).expect("a valid id"),
            revision: 4,
        }
        .to_le_bytes(),
        WindowEvent::AppBarEntered {
            item: AppMenuItemId::new(3).expect("a valid id"),
            revision: 5,
        }
        .to_le_bytes(),
        WindowEvent::OpenRequested.to_le_bytes(),
        WindowEvent::AlertClosed {
            alert_id: 5,
            outcome: AlertOutcome::Chosen { index: 3 },
        }
        .to_le_bytes(),
        WindowEvent::AlertClosed {
            alert_id: 5,
            outcome: AlertOutcome::Dismissed,
        }
        .to_le_bytes(),
        WindowEvent::Authorised {
            window_id: Some(3),
            outcome: AuthorisedOutcome::Captured {
                exit_code: 1,
                len: 64,
            },
        }
        .to_le_bytes(),
        WindowEvent::Authorised {
            window_id: None,
            outcome: AuthorisedOutcome::Declined,
        }
        .to_le_bytes(),
        WindowEvent::FolderPicked {
            window_id: 3,
            files: 2,
            left_out: 1,
        }
        .to_le_bytes(),
        WindowEvent::FilePicked {
            window_id: 3,
            handle: 9,
            writable: true,
        }
        .to_le_bytes(),
        WindowEvent::SubtreePicked {
            window_id: 3,
            handle: 9,
            writable: false,
        }
        .to_le_bytes(),
        WindowEvent::PickCancelled { window_id: 3 }.to_le_bytes(),
        WindowEvent::DocumentsFolder { handle: 9 }.to_le_bytes(),
        WindowEvent::DocumentsFolderRefused {
            refusal: DocumentsRefusal::NotTheirs,
        }
        .to_le_bytes(),
        WindowEvent::ToolMoved {
            window_id: 3,
            over: ToolOver::Parent { x: 10, y: 20 },
            ended: true,
        }
        .to_le_bytes(),
        WindowEvent::PreviewRendered {
            window_id: 3,
            subject: PreviewSubject::Screensaver(3),
            width: 144,
            height: 81,
            outcome: PreviewOutcome::Unavailable,
        }
        .to_le_bytes(),
        WindowEvent::Shown {
            window_id: 3,
            shown: false,
        }
        .to_le_bytes(),
        WindowEvent::FramePresented {
            window_id: 3,
            serial: 12,
            at_ns: 16_666_667,
            shown: true,
        }
        .to_le_bytes(),
    ];
    events.extend(seeded_transfer_events());
    events.extend(seeded_placement_events());
    events.extend(seeded_hosted_events());
    events.extend(seeded_carried_events());
    events
}

/// The pointer of a guest's drag over each thing it may be.
fn seeded_carried_events() -> [[u8; WindowEvent::WIRE_LEN]; 3] {
    use tairix_abi::window_ipc::{DragSpot, HostedDragOver, PointerAction};
    [
        HostedDragOver::Elsewhere,
        HostedDragOver::Window(3),
        HostedDragOver::Slot(9),
    ]
    .map(|over| {
        WindowEvent::HostedDrag {
            window_id: 4,
            at: DragSpot { x: -7, y: 900 },
            over,
            action: PointerAction::Moved,
            modifiers: tairix_abi::input::Modifiers::default(),
        }
        .to_le_bytes()
    })
}

/// A press of each button on a hosted slot.
fn seeded_hosted_events() -> [[u8; WindowEvent::WIRE_LEN]; 3] {
    use tairix_abi::window_ipc::SlotPress;
    [SlotPress::Primary, SlotPress::Secondary, SlotPress::Middle].map(|press| {
        WindowEvent::HostedSlotPressed {
            slot_id: 9,
            press,
            revision: 2,
        }
        .to_le_bytes()
    })
}

/// The events that tell a window where the desktop put it, or ask it to
/// scroll.
fn seeded_placement_events() -> [[u8; WindowEvent::WIRE_LEN]; 3] {
    [
        WindowEvent::Moved {
            window_id: 3,
            dx: 5,
            dy: -6,
            held: true,
        }
        .to_le_bytes(),
        WindowEvent::Restacked {
            window_id: 3,
            depth: 1,
            moved: true,
        }
        .to_le_bytes(),
        WindowEvent::ScrollRequested {
            window_id: 3,
            axis: tairix_abi::window_ipc::ScrollAxis::Horizontal,
            request: tairix_abi::window_ipc::ScrollRequest::To(48),
        }
        .to_le_bytes(),
    ]
}

/// The events that carry a drag, a save or a file over a window, one of each
/// shape.
fn seeded_transfer_events() -> [[u8; WindowEvent::WIRE_LEN]; 6] {
    [
        WindowEvent::DragOver {
            window_id: 3,
            serial: 5,
            at: DragAt::Window { x: 10, y: 20 },
            shift: true,
        }
        .to_le_bytes(),
        WindowEvent::DragEnded {
            window_id: 3,
            site: DropSite::Window {
                window_id: 4,
                x: 1,
                y: 2,
                operation: DropOperation::Move,
            },
        }
        .to_le_bytes(),
        WindowEvent::SaveOffered {
            window_id: 3,
            serial: 6,
            x: 10,
            y: 20,
        }
        .to_le_bytes(),
        WindowEvent::FileOffered {
            window_id: 3,
            drag: 4,
            serial: 7,
            x: 11,
            y: 21,
        }
        .to_le_bytes(),
        WindowEvent::SaveOfferEnded {
            window_id: 3,
            serial: 6,
            dropped: Some((10, 20)),
        }
        .to_le_bytes(),
        WindowEvent::SaveOfferEnded {
            window_id: 3,
            serial: 6,
            dropped: None,
        }
        .to_le_bytes(),
    ]
}

#[test]
fn structured_icon_bar_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the icon-bar declaration and
    // its two outcome events from well-formed frames. A bit-flip lands as
    // readily on a row's kind, flag byte, parent index, one of its three
    // text lengths, its item id, the declaration's text length, or the text
    // block itself as on the header, and every one of them must fail closed.
    let declare = WindowRequest::SetAppBar(AppBar {
        event_endpoint: 0xE117_0000_0000_0009,
        click: AppBarClick::Open,
        menu: fuzz_menu(AppMenu::EMPTY),
        revision: 3,
    });
    // The seed is the frame a client actually sends — exactly the
    // declaration's own length. Feeding a padded buffer instead would be
    // refused on length alone and would never reach the row decoder these
    // flips exist to exercise.
    let mut base = std::vec![0u8; WindowRequest::MAX_WIRE_LEN + 1];
    let len = declare
        .encode(&mut base)
        .expect("the max frame holds any request");
    each_bit_flipped(&mut base[..=len], |frame| {
        exercise(&frame[..len]);
        // A truncated and an over-long spelling of the same flipped frame
        // must both fail closed rather than be read short.
        exercise(&frame[..len - 1]);
        exercise(frame);
    });
    for mut base in seeded_window_events() {
        each_bit_flipped(&mut base, exercise);
    }
}

/// Every cue request and answer, seeded and bit-flipped: a flip lands on the
/// event, when it is answered, a reserved byte, the outcome or its silence as
/// readily as on the header, and each must fail closed or round-trip.
#[test]
fn structured_cue_inputs_with_corrupted_fields_never_panic() {
    let encoded = |request: CueRequest<'_>| {
        let mut frame = [0u8; CUE_REQUEST_MAX];
        let len = request.encode(&mut frame).expect("encodes");
        frame[..len].to_vec()
    };
    let mut files = [0u64; SoundEvent::ALL.len()];
    files[SoundEvent::Error.index()] = 3;
    let requests = SoundEvent::ALL
        .into_iter()
        .flat_map(|event| {
            [Answer::Started, Answer::PlayedOut]
                .map(|answer| encoded(CueRequest::Cue { event, answer }))
        })
        .chain([encoded(CueRequest::Policy {
            document: "sound.enabled = false\nsound.gain = -6dB\n",
            files,
        })]);
    for mut base in requests {
        each_bit_flipped(&mut base, exercise);
    }
    let answers = [
        Ok(CueOutcome::Played),
        Ok(CueOutcome::Silent(Silence::NoDevice)),
        Err(tairix_abi::Errno::SeatNotOwner),
    ]
    .map(encode_cue_reply);
    for mut base in answers {
        each_bit_flipped(&mut base, exercise);
    }
}

/// Every menu-open outcome, seeded and bit-flipped.
///
/// The three answers share one event frame, so a flip lands as readily on the
/// outcome discriminant, the open id, the chosen row's id, or the refusal
/// reason as on the header — and an outcome stating a field its own case does
/// not carry must fail closed rather than be read as another answer.
#[test]
fn structured_menu_outcome_inputs_with_corrupted_fields_never_panic() {
    let outcomes = [
        MenuOutcome::Chosen(AppMenuItemId::new(7).expect("a valid id")),
        MenuOutcome::Entered(AppMenuItemId::new(90).expect("a valid id")),
        MenuOutcome::Dismissed,
        MenuOutcome::Refused(MenuRefusal::NoDisplay),
        MenuOutcome::Refused(MenuRefusal::SeatBusy),
        MenuOutcome::Refused(MenuRefusal::NoResources),
    ];
    for outcome in outcomes {
        let mut base = WindowEvent::MenuClosed {
            owner: MenuOwner::Window(4),
            open_id: 11,
            revision: 3,
            outcome,
        }
        .to_le_bytes();
        each_bit_flipped(&mut base, exercise);
    }
    let item = AppMenuItemId::new(7).expect("a valid id");
    for owner in [MenuOwner::Window(4), MenuOwner::Slot(0x0003_0000_0002)] {
        let mut closed = WindowEvent::MenuClosed {
            owner,
            open_id: 11,
            revision: 3,
            outcome: MenuOutcome::Chosen(item),
        }
        .to_le_bytes();
        each_bit_flipped(&mut closed, exercise);
        for mut asked in [
            WindowEvent::MenuChosen {
                owner,
                open_id: 11,
                revision: 3,
                item,
            },
            WindowEvent::MenuChildWanted {
                owner,
                open_id: 11,
                revision: 3,
                item,
            },
            WindowEvent::MenuChildLeft {
                owner,
                open_id: 11,
                revision: 3,
                item,
            },
        ]
        .map(|event| event.to_le_bytes())
        {
            each_bit_flipped(&mut asked, exercise);
        }
    }
}

#[test]
fn structured_notify_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the notification requests
    // from well-formed frames: a bit-flip of any byte — magic, version,
    // op, key, severity, a length prefix, or a title/body byte — must
    // fail closed, never panic.
    let raise = NotifyRequest::Raise {
        key: 0x1234_5678,
        severity: NotifySeverity::Warning,
        title: NotifyTitle::new("Battery low").expect("a valid title"),
        body: NotifyBody::new("12% remaining.").expect("a valid body"),
    }
    .to_le_bytes();
    let clear = NotifyRequest::Clear { key: 9 }.to_le_bytes();
    for mut base in [raise, clear] {
        each_bit_flipped(&mut base, exercise);
    }
}

#[test]
fn structured_pinboard_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the pinboard apply request
    // from a well-formed frame: a bit-flip of any byte — magic, version,
    // op, the reserved pair, the length prefix, or a document byte —
    // must fail closed, never panic.
    let encoded = |request: PinboardRequest| {
        let mut frame = [0u8; PINBOARD_MAX_REQUEST];
        let len = request.encode(&mut frame).expect("encodes");
        frame[..len].to_vec()
    };
    let document = PinboardDocument::new(
        "wallpaper none\nfit fill\nbackdrop theme\nicons leading\nsort name\n",
    )
    .expect("a valid document");
    let mut files = [SoundFile::Theme; SoundEvent::ALL.len()];
    files[SoundEvent::Bell.index()] = SoundFile::Chosen("ding.flac");
    files[SoundEvent::Info.index()] = SoundFile::Unavailable("gone.wav");
    let mut reading = [0u8; PINBOARD_MAX_REPLY];
    let reading_len = encode_sound_reading(
        Ok(&SoundReading {
            document: "sound.enabled = true\n",
            files,
        }),
        &mut reading,
    )
    .expect("encodes");
    let mut themes = [0u8; PINBOARD_MAX_REPLY];
    let themes_len = encode_sound_themes(&["TAIRiX", "Glass"], &mut themes).expect("encodes");
    let frames = [
        encoded(PinboardRequest::Apply { document }),
        encoded(PinboardRequest::SoundRead),
        encoded(PinboardRequest::SoundThemes { from: 8 }),
        encoded(PinboardRequest::SoundApply { document }),
        encoded(PinboardRequest::SoundPick {
            event: SoundEvent::Error,
        }),
        encoded(PinboardRequest::SoundUseTheme {
            event: SoundEvent::Bell,
        }),
        encoded(PinboardRequest::ApplyFiles { document }),
        reading[..reading_len].to_vec(),
        themes[..themes_len].to_vec(),
    ];
    for mut base in frames {
        each_bit_flipped(&mut base, exercise);
    }
}

#[test]
fn structured_switchboard_inputs_with_corrupted_fields_never_panic() {
    // Walk the accepted/rejected boundary of the tray-summary publish
    // request from a well-formed frame carrying every optional block: a
    // bit-flip of any byte — magic, version, op, a count, the pressure
    // kind or level, a permille, a length prefix, or a name byte — must
    // fail closed, never panic.
    let mut base = SwitchboardRequest::PublishSummary {
        summary: TraySummary {
            jobs: 4,
            recovery: 1,
            cpu_busy_permille: Permille::new(640).expect("a valid fraction"),
            pressure: Some(TrayPressure {
                kind: TrayPressureKind::Memory,
                level: Permille::new(870).expect("a valid fraction"),
                count: TrayPressureCount::new(2).expect("a valid count"),
            }),
            top_task: Some(TrayTask {
                name: TrayTaskName::new("compositor").expect("a valid name"),
                cpu_permille: Permille::new(250).expect("a valid fraction"),
            }),
            power_capable: true,
        },
    }
    .to_le_bytes();
    each_bit_flipped(&mut base, exercise);

    // The owner-directed operations reach a stranger's window, so walk their
    // boundary too: a flipped op, a flipped owner id, or a dirtied reserved
    // byte must refuse rather than resolve some other owner.
    for mut base in [
        SwitchboardRequest::ActivateOwner { owner: 0x0102_0304 }.to_le_bytes(),
        SwitchboardRequest::RestartOwner { owner: 7 }.to_le_bytes(),
    ] {
        each_bit_flipped(&mut base, exercise);
    }
}

#[test]
fn structured_network_reports_with_corrupted_fields_never_panic() {
    use tairix_abi::net_ipc::{
        NetAddrFamily, NetAddrState, NetIfAddr, NetInterfaceStateRecord, IF_NAME_LEN,
        NET_IF_MAX_ADDRS,
    };
    let interface = |name: &[u8], link_up, addrs: &[NetIfAddr]| {
        let mut bytes = [0u8; IF_NAME_LEN];
        bytes[..name.len()].copy_from_slice(name);
        let mut slots = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
        slots[..addrs.len()].copy_from_slice(addrs);
        NetInterfaceStateRecord {
            name: bytes,
            kind: tairix_abi::net_ipc::NetIfKind::Ethernet,
            link_up,
            addr_count: u8::try_from(addrs.len()).expect("a few"),
            addrs: slots,
            discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
        }
    };
    let v4 = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr: [10, 0, 2, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        temporary: false,
    };
    let v6 = NetIfAddr {
        family: NetAddrFamily::V6,
        prefix: 64,
        state: NetAddrState::Tentative,
        addr: [
            0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0, 0xff, 0xfe, 0x12, 0x34, 0x56,
        ],
        temporary: false,
    };
    let report = NetworkReport::measured(&[
        interface(b"eth0", true, &[v4, v6]),
        interface(b"eth1", false, &[]),
    ]);
    let mut base = report.to_le_bytes();
    each_bit_flipped(&mut base, exercise);
    mutate_within_budget(
        "structured_network_reports_with_corrupted_fields_never_panic",
        &base,
    );
}

/// Frames [`mutate_within_budget`] tries per round: each costs every decoder
/// a read of a whole long frame, so a round is shorter than the short-input
/// loop's.
const MUTATIONS_PER_ROUND: u64 = 1_000;

/// Exercise `base`, a frame too long for the short-input loop to reach, with
/// up to four of its bytes rewritten at random, until the run's budget is
/// spent: the single-bit sweep never puts two faults in one frame.
fn mutate_within_budget(name: &str, base: &[u8]) {
    let mut rng =
        tairix_fuzzseed::Prng::new(tairix_fuzzseed::start(name, tairix_fuzzseed::FUZZ_SEED_ENV));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut frame = base.to_vec();
    loop {
        for _ in 0..MUTATIONS_PER_ROUND {
            frame.copy_from_slice(base);
            for _ in 0..=rng.below(4) {
                let at = rng.below(frame.len());
                frame[at] = rng.next_u8();
            }
            exercise(&frame);
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
}

#[test]
fn structured_machine_reports_with_corrupted_fields_never_panic() {
    // The report the session draws over the lock: walk the boundary of a
    // frame carrying every reading — a flipped presence bit, count, length
    // prefix, share, availability, link or name byte must refuse or decode to
    // exactly what it encodes, never panic.
    let share = |value| Permille::new(value).expect("a valid fraction");
    let name = |text| TrayTaskName::new(text).expect("a valid name");
    let device = MachineDevice {
        name: MachineDeviceName::new("nvme0 · root").expect("a valid name"),
        availability: tairix_abi::sysinfo::MountAvailability::Degraded,
        capacity: Some(DeviceCapacity::new(1 << 40, 1 << 39).expect("a capacity")),
        busy: Some(share(330)),
        read_rate: Some(1 << 24),
        write_rate: Some(1 << 20),
    };
    let interface = MachineInterface {
        name: MachineInterfaceName::new("eth0").expect("a valid name"),
        link_up: Some(true),
        receive_rate: Some(1 << 22),
        send_rate: Some(1 << 18),
    };
    let mut base = MachineReport {
        period: ReportPeriod::from_millis(2_000).expect("a period"),
        scope: MachineScope::Machine,
        host: Some(MachineHost::new("rack-07").expect("a valid name")),
        uptime: Some(tairix_abi::Duration64::from_secs(86_400)),
        cpu: MachineCpu {
            busy: Some(share(450)),
            pressured: false,
            load: Some(tairix_abi::sysinfo::LoadAverage {
                load1: 1 << 11,
                load5: 1 << 10,
                load15: 1 << 9,
                runnable: 2,
                total_tasks: 120,
                users: 1,
            }),
            cores: MachineCores::new([Some(share(900)), None, Some(share(10))]).expect("cores"),
            history: MachineHistory::new(&[100, 450, 1000]).expect("a history"),
        },
        memory: MachineMemory {
            committed: Some(MachineCommitted::new(8 << 30, share(700)).expect("committed")),
            band: Some(tairix_abi::sysinfo::MemoryBand::new(1).expect("a band")),
            pressured: true,
            composition: Some(
                MachineComposition::new(
                    [1 << 30, 1 << 29, 1 << 20, 1 << 28, 0, 1 << 25],
                    1 << 31,
                    8 << 30,
                )
                .expect("a composition"),
            ),
            history: MachineHistory::new(&[690, 700]).expect("a history"),
        },
        tasks: MachineTasks::new(
            Some(120),
            1,
            2,
            &[
                MachineTask {
                    name: Some(name("postgres")),
                    owner: tairix_abi::switchboard_ipc::TaskOwner::Own,
                    cpu: share(600),
                    memory_bytes: 1 << 31,
                },
                MachineTask {
                    name: Some(name("nginx")),
                    owner: tairix_abi::switchboard_ipc::TaskOwner::Other,
                    cpu: share(120),
                    memory_bytes: 1 << 27,
                },
            ],
        )
        .expect("tasks"),
        storage: Some(MachineStorage::new(3, &[device]).expect("storage")),
        network: Some(MachineNetwork::new(2, &[interface]).expect("network")),
    }
    .to_le_bytes();
    each_bit_flipped(&mut base, exercise);
    mutate_within_budget(
        "structured_machine_reports_with_corrupted_fields_never_panic",
        &base,
    );
}

#[test]
fn structured_switchboard_commands_with_corrupted_fields_never_panic() {
    // The session -> monitor direction is decoded from an unreserved
    // mailbox any process can send to, so walk the accepted/rejected
    // boundary of every command: a flipped section, count, total, owner
    // slot, frame count, or power-action discriminant must fail closed,
    // never panic.
    let open = SwitchboardCommand::OpenPanel {
        section: CommandSection::Recovery,
    }
    .to_le_bytes();
    let report = SwitchboardCommand::SeatReport {
        report: SeatReport::new(5, &[3, 9, 0x0102_0304]).expect("a truthful report"),
    }
    .to_le_bytes();
    let frame = SwitchboardCommand::FrameReport {
        report: FrameReport {
            screen_px: 1920 * 1080,
            damaged_px: 3_200,
            blended_px: 6_400,
            opaque_px: 1_100,
            dirty_rects: 2,
            present_calls: 2,
            chrome_hits: 1,
            chrome_misses: 0,
            layers: 0,
        },
    }
    .to_le_bytes();
    let power = SwitchboardCommand::Power {
        action: PowerAction::Restart,
    }
    .to_le_bytes();
    let watch = SwitchboardCommand::WatchMachine { watch: true }.to_le_bytes();
    for mut base in [open, report, frame, power, watch] {
        each_bit_flipped(&mut base, exercise);
    }
}

/// Every bit of a canonical change batch, flipped: each result is refused
/// whole or round-trips byte for byte. Random bytes rarely reach a batch
/// whose header, count and every record all agree.
#[test]
fn dir_change_batches_with_flipped_bits_round_trip_or_are_refused() {
    let entry = DirEntry {
        kind: FileKind::Regular,
        size: 42,
        allocated: 4096,
        modified: tairix_abi::Time64::from_secs(1_700_000_000),
        id: tairix_abi::FileId {
            volume: [7; 16],
            node: 9,
        },
        nlink: 1,
        name: b"report.txt",
        content_gen: 0,
    };
    let changes = [
        DirChange::Present(entry),
        DirChange::Absent(b"old.log"),
        DirChange::Arrived(entry),
    ];
    let mut canonical = vec![0u8; 512];
    let mut at =
        DirChangeBatch::encode_header(&mut canonical, tairix_abi::DirWatchStatus::Changes, true, 3)
            .expect("header");
    for change in &changes {
        at += change.encode_into(&mut canonical[at..]).expect("record");
    }
    canonical.truncate(at);
    assert!(DirChangeBatch::decode(&canonical).is_ok());
    for bit in 0..canonical.len() * 8 {
        let mut flipped = canonical.clone();
        flipped[bit / 8] ^= 1 << (bit % 8);
        exercise_dir_changes(&flipped);
    }
}

/// Every key a board answer holds, the longest string among them, seeded and
/// bit-flipped: a random input never lands a canonical key, so without a seed
/// only the empty answer is ever accepted.
#[test]
fn platform_answers_with_flipped_bits_round_trip_or_are_refused() {
    use tairix_abi::hwtree::{
        HwDeviceClass, HwMatchKey, HwNode, HW_COMPATIBLE_MAX, HW_NODE_MAX_MATCH_KEYS, HW_NODE_ROOT,
        HW_NODE_ROOT_ID,
    };
    use tairix_abi::Errno;
    let longest = [b'v'; HW_COMPATIBLE_MAX];
    let mut root = HwNode::new(HW_NODE_ROOT_ID, HW_NODE_ROOT, HwDeviceClass::Root);
    for name in [
        &longest[..],
        b"vendor,board",
        b"vendor,soc",
        b"vendor,family",
    ] {
        root.push_match_key(HwMatchKey::compatible(name).expect("fits"))
            .expect("room for every key");
    }
    let mut seed = [0u8; PlatformCompatible::WIRE_MAX];
    let len = PlatformCompatible::of(&root)
        .encode(&mut seed)
        .expect("fits");
    assert_eq!(len, HW_NODE_MAX_MATCH_KEYS * HwMatchKey::WIRE_LEN);
    exercise(&seed[..len]);
    let mut accepted = 0usize;
    for bit in 0..len * 8 {
        let mut flipped = seed;
        flipped[bit / 8] ^= 1 << (bit % 8);
        accepted += usize::from(PlatformCompatible::decode(&flipped[..len]).is_ok());
        exercise(&flipped[..len]);
    }
    assert!(accepted > 0, "the round trip sees a real key");
    let mut over = seed.to_vec();
    over.extend_from_slice(&seed[..HwMatchKey::WIRE_LEN]);
    assert_eq!(
        PlatformCompatible::decode(&over),
        Err(Errno::LengthOutOfRange)
    );
}
