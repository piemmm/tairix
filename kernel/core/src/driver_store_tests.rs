//! Behavioural tests for the boot-time driver-store enumeration
//! ([`crate::driver_store::StoreWalk`]): the nested-store
//! success path, the fail-closed refusals, the validation bounds, and the
//! single audit record.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::driver::filesystem::NodeSecurity;

use crate::driver_store::{
    DriverImageError, DriverImageReader, StoreWalk, DRIVER_STORE_PATH, MAX_DRIVER_IMAGE_LEN,
    MAX_STORE_DEPTH, MAX_STORE_DRIVERS,
};
use crate::fs::VfsError;
use crate::test_sink::TestSink;
use crate::test_store::MockStore;
use tairix_abi::Errno;

/// Walk the whole store while the shared log-level guard is held.
///
/// The scan's one audit record is emitted at `Level::Info` through the
/// `tairix_log` threshold, which is a single process-global atomic: a sibling
/// test pinning it below `Info` for its own body would otherwise drop the
/// record and leave [`scanned_record`] looking at an empty sink.
fn scan(fs: &mut MockStore, sink: &TestSink) -> Vec<String> {
    crate::test_sink::with_log_level(tairix_log::Level::Info, || {
        let mut walk = StoreWalk::begin(fs, DRIVER_STORE_PATH);
        let mut found = Vec::new();
        while let Some(folder) = walk.next_folder(fs) {
            found.extend(folder);
        }
        walk.audit(sink);
        found
    })
}

fn scanned_record(sink: &TestSink) -> (usize, usize) {
    let events = sink.snapshot();
    assert_eq!(events.len(), 1, "exactly one scan record is emitted");
    let event = &events[0];
    assert_eq!(event.id.0, 4042);
    let field = |key: &str| -> usize {
        event
            .fields
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or_else(|| panic!("field {key} present and numeric"))
    };
    (field("drivers"), field("skipped"))
}

#[test]
fn a_nested_store_enumerates_every_bundle_in_order() {
    let mut fs = MockStore::new();
    // The chain drivers, nested `<class>[/<leaf>]/<driver>/Run`.
    fs.add_file("/System/Drivers/bus_usb/Run");
    fs.add_file("/System/Drivers/pcie/host/driver/Run");
    fs.add_file("/System/Drivers/usb_hid/Run");

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert_eq!(
        drivers,
        alloc::vec![
            "/System/Drivers/bus_usb/Run".to_string(),
            "/System/Drivers/pcie/host/driver/Run".to_string(),
            "/System/Drivers/usb_hid/Run".to_string(),
        ]
    );
    assert_eq!(scanned_record(&sink), (3, 0));
}

/// The folders a boot goes on from are walked before the others, each kind in the
/// order the volume has them, and the walk tells when the last of those is.
#[test]
fn the_folders_a_boot_goes_on_from_are_walked_first() {
    let mut fs = MockStore::new();
    for path in [
        "audio/pwm",
        "bus_pcie/host",
        "clock/pll",
        "input/hid",
        "input/kbd",
    ] {
        fs.add_file(&alloc::format!("/System/Drivers/{path}/Run"));
    }
    let mut walk = StoreWalk::begin(&mut fs, DRIVER_STORE_PATH);
    let mut walked = Vec::new();
    while let Some(folder) = walk.next_folder(&mut fs) {
        walked.push((folder.len(), folder[0].clone(), walk.first_left()));
    }
    let expected = [
        (1, "bus_pcie/host", true),
        (2, "input/hid", false),
        (1, "audio/pwm", false),
        (1, "clock/pll", false),
    ]
    .map(|(found, path, left)| (found, alloc::format!("/System/Drivers/{path}/Run"), left));
    assert_eq!(walked, expected);
}

#[test]
fn what_a_bundle_carries_beside_its_run_is_no_image() {
    let mut fs = MockStore::new();
    fs.add_file("/System/Drivers/network/radio/Run");
    fs.add_file("/System/Drivers/network/radio/Firmware/radio.bin");
    fs.add_file("/System/Drivers/network/radio/Firmware/Run");
    fs.add_file("/System/Drivers/network/radio/notes.txt");

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert_eq!(
        drivers,
        alloc::vec!["/System/Drivers/network/radio/Run".to_string()]
    );
    assert_eq!(scanned_record(&sink), (1, 0), "and nothing was skipped");
}

#[test]
fn a_missing_store_is_not_an_error_and_yields_nothing() {
    // `/System` exists but `/System/Drivers` does not — a driverless
    // install autoloads nothing, never an error.
    let mut fs = MockStore::new();
    fs.add_dir("/System");

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert!(drivers.is_empty());
    // The absent store root is the legitimate "no drivers" case: not a
    // skipped entry.
    assert_eq!(scanned_record(&sink), (0, 0));
}

#[test]
fn an_entirely_absent_system_tree_yields_nothing() {
    // Not even `/System` exists; the store-root listing simply fails and
    // the scan is empty.
    let mut fs = MockStore::new();

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert!(drivers.is_empty());
    assert_eq!(scanned_record(&sink), (0, 0));
}

#[test]
fn an_unreadable_subdirectory_is_skipped_and_the_walk_continues() {
    let mut fs = MockStore::new();
    fs.add_file("/System/Drivers/bus_usb/Run");
    let private = fs.add_dir("/System/Drivers/private");
    fs.add_file("/System/Drivers/private/secret/Run");
    // The subdir is owned by another user with no group/other access: the
    // uid-0 boot identity cannot list it (no bypass).
    fs.set_security(private, NodeSecurity::new(0o700, 7, 7));

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    // The readable driver is found; the unreadable subtree is skipped.
    assert_eq!(
        drivers,
        alloc::vec!["/System/Drivers/bus_usb/Run".to_string()]
    );
    assert_eq!(scanned_record(&sink), (1, 1));
}

#[test]
fn a_node_below_the_depth_bound_is_refused() {
    let mut fs = MockStore::new();
    // Build a directory chain `MAX_STORE_DEPTH + 1` levels below the store,
    // with a regular file at the bottom that the bound must exclude.
    let mut path = String::from("/System/Drivers");
    for level in 0..=MAX_STORE_DEPTH {
        path.push_str("/d");
        path.push_str(&level.to_string());
    }
    path.push_str("/Run");
    fs.add_file(&path);
    // A reachable driver one level down to prove the walk still produced
    // output.
    fs.add_file("/System/Drivers/shallow/Run");

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert_eq!(
        drivers,
        alloc::vec!["/System/Drivers/shallow/Run".to_string()]
    );
    let (found, skipped) = scanned_record(&sink);
    assert_eq!(found, 1);
    assert!(skipped >= 1, "the over-deep directory is refused");
}

#[test]
fn the_driver_count_is_bounded() {
    let mut fs = MockStore::new();
    let total = MAX_STORE_DRIVERS + 5;
    for i in 0..total {
        fs.add_file(&alloc::format!("/System/Drivers/drv{i:04}/Run"));
    }

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert_eq!(drivers.len(), MAX_STORE_DRIVERS);
    let (found, skipped) = scanned_record(&sink);
    assert_eq!(found, MAX_STORE_DRIVERS);
    assert_eq!(skipped, total - MAX_STORE_DRIVERS);
}

#[test]
fn an_empty_store_directory_yields_nothing() {
    let mut fs = MockStore::new();
    // `/System/Drivers` exists but is empty.
    fs.add_dir("/System/Drivers");

    let sink = TestSink::new();
    let drivers = scan(&mut fs, &sink);

    assert!(drivers.is_empty());
    assert_eq!(scanned_record(&sink), (0, 0));
}

// --- DriverImageReader -------------------------------------------------

#[test]
fn read_image_returns_a_bundle_byte_for_byte() {
    let mut fs = MockStore::new();
    let bytes = b"\x7fELF-ish driver bundle";
    fs.add_file_with("/System/Drivers/usb_hid", bytes);

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    reader
        .read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/usb_hid",
            &mut buf,
        )
        .expect("a readable in-store file");

    assert_eq!(buf.as_slice(), bytes.as_slice());
}

#[test]
fn a_prefix_read_reads_the_head_of_a_bundle_and_no_more() {
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Drivers/nic", b"MANIFEST|program bytes");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = alloc::vec![0xAAu8];
    reader
        .read_image_prefix(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/nic",
            8,
            &mut buf,
        )
        .expect("a readable in-store file");
    assert_eq!(buf, b"\xAAMANIFEST");

    buf.clear();
    reader
        .read_image_prefix(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/nic",
            4096,
            &mut buf,
        )
        .expect("a bundle shorter than the prefix");
    assert_eq!(buf.as_slice(), b"MANIFEST|program bytes");
}

/// Regression: the reader stat-ed a bundle's path and then read it, walking
/// every directory on the way twice.
#[test]
fn a_bundle_and_a_boot_file_are_each_read_in_one_walk() {
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Drivers/network/nic", b"MANIFEST|program bytes");
    fs.add_file_with("/System/Security/Users", b"root:x:0:0");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    reader
        .read_image_prefix(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/network/nic",
            8,
            &mut buf,
        )
        .expect("an in-store bundle");
    assert_eq!(buf.as_slice(), b"MANIFEST");
    assert_eq!(fs.lookups, 4, "one lookup per path component");

    fs.lookups = 0;
    let file = crate::fs::BootstrapFile {
        path: "/System/Security/Users",
        max_len: 64,
    };
    let bytes = crate::fs::read_bootstrap_file(&mut fs, file).expect("a readable boot file");
    assert_eq!(bytes.as_slice(), b"root:x:0:0");
    assert_eq!(fs.lookups, 3);
}

#[test]
fn a_prefix_read_still_refuses_a_bundle_too_large_to_load() {
    let mut fs = MockStore::new();
    let id = fs.add_file_with("/System/Drivers/huge", b"small actual body");
    fs.set_reported_size(id, MAX_DRIVER_IMAGE_LEN as u64 + 1);

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_image_prefix(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/huge",
            16,
            &mut buf
        ),
        Err(DriverImageError::TooLarge)
    );
    assert!(buf.is_empty());
}

#[test]
fn a_bundle_the_heap_cannot_hold_fails_closed() {
    const SIZE: usize = 1 << 20;
    let mut fs = MockStore::new();
    let id = fs.add_file_with("/System/Drivers/big", b"body");
    fs.set_reported_size(id, SIZE as u64);
    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = alloc::vec![0x11u8];

    crate::test_alloc::refuse_allocations_from_on_current_thread(SIZE);
    let read = reader.read_image(&mut fs, DRIVER_STORE_PATH, "/System/Drivers/big", &mut buf);
    crate::test_alloc::refuse_allocations_on_current_thread(false);

    assert_eq!(read, Err(DriverImageError::OutOfMemory));
    assert_eq!(buf, alloc::vec![0x11u8]);
}

#[test]
fn read_image_appends_rather_than_overwrites() {
    // The `ImageSource` contract appends to a (pre-cleared, pre-sized)
    // buffer; prove a non-empty prefix is preserved.
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Drivers/bus_usb", b"BODY");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = alloc::vec![0xAAu8, 0xBB];
    reader
        .read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/bus_usb",
            &mut buf,
        )
        .expect("a readable in-store file");

    assert_eq!(buf, alloc::vec![0xAA, 0xBB, b'B', b'O', b'D', b'Y']);
}

#[test]
fn read_image_reads_an_empty_bundle_as_zero_bytes() {
    // An empty file is read as zero bytes (the load gate rejects it as
    // truncated later — not the reader's job).
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Drivers/empty", &[]);

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    reader
        .read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/empty",
            &mut buf,
        )
        .expect("an empty in-store file reads cleanly");

    assert!(buf.is_empty());
}

#[test]
fn read_image_refuses_a_path_outside_the_store() {
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Security/Users", b"secret");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    // A path outside `/System/Drivers/` is refused before any fs access: the reader only ever reads driver bundles.
    assert_eq!(
        reader.read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Security/Users",
            &mut buf
        ),
        Err(DriverImageError::OutsideStore)
    );
    assert!(buf.is_empty());
}

#[test]
fn read_image_refuses_the_store_directory_itself() {
    let mut fs = MockStore::new();
    fs.add_dir("/System/Drivers");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    // The store directory is not strictly *below* the store.
    assert_eq!(
        reader.read_image(&mut fs, DRIVER_STORE_PATH, "/System/Drivers", &mut buf),
        Err(DriverImageError::OutsideStore)
    );
    // A sibling whose name merely shares the prefix is also refused.
    assert_eq!(
        reader.read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/DriversExtra/x",
            &mut buf
        ),
        Err(DriverImageError::OutsideStore)
    );
}

#[test]
fn read_image_reports_a_missing_bundle_as_not_found() {
    let mut fs = MockStore::new();
    fs.add_dir("/System/Drivers");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/absent",
            &mut buf
        ),
        Err(DriverImageError::Vfs(VfsError::NotFound))
    );
    assert!(buf.is_empty());
}

#[test]
fn read_image_refuses_a_directory() {
    let mut fs = MockStore::new();
    fs.add_dir("/System/Drivers/display");

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/display",
            &mut buf
        ),
        Err(DriverImageError::NotAFile)
    );
}

/// A link planted in a bundle is no file of it: followed, it would reach a
/// file anywhere the boot identity can read.
#[test]
fn a_store_read_refuses_a_link_at_the_final_component() {
    let mut fs = MockStore::new();
    fs.add_file_with("/System/Security/Keys/secret", b"key material");
    fs.add_symlink(
        "/System/Drivers/network/radio/Firmware/fw.bin",
        "/System/Security/Keys/secret",
    );

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_range(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/network/radio/Firmware/fw.bin",
            64,
            0,
            64,
            &mut buf
        ),
        Err(DriverImageError::NotAFile)
    );
    assert!(buf.is_empty(), "nothing read through it");
}

#[test]
fn read_image_refuses_an_oversized_bundle_before_reading() {
    let mut fs = MockStore::new();
    // A file whose *stated* size exceeds the validation bound: refused
    // before a single byte (and before any large allocation).
    let id = fs.add_file_with("/System/Drivers/huge", b"small actual body");
    fs.set_reported_size(id, MAX_DRIVER_IMAGE_LEN as u64 + 1);

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_image(&mut fs, DRIVER_STORE_PATH, "/System/Drivers/huge", &mut buf),
        Err(DriverImageError::TooLarge)
    );
    assert!(buf.is_empty());
}

#[test]
fn read_image_refuses_a_bundle_the_boot_identity_may_not_read() {
    let mut fs = MockStore::new();
    let id = fs.add_file_with("/System/Drivers/guarded", b"body");
    // Owned by another user, no group/other read: the uid-0 boot identity
    // is refused (no bypass).
    fs.set_security(id, NodeSecurity::new(0o600, 7, 7));

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_image(
            &mut fs,
            DRIVER_STORE_PATH,
            "/System/Drivers/guarded",
            &mut buf
        ),
        Err(DriverImageError::Vfs(VfsError::PermissionDenied))
    );
    assert!(buf.is_empty());
}

#[test]
fn read_image_unwinds_the_buffer_on_a_short_read() {
    let mut fs = MockStore::new();
    // `stat` claims more bytes than `read_at` can serve (a short read);
    // the partial bytes are discarded and `buf` is left at entry length.
    let id = fs.add_file_with("/System/Drivers/torn", b"only four");
    fs.set_reported_size(id, 9999);

    let reader = DriverImageReader::open().expect("root mount builds");
    let mut buf = alloc::vec![0x11u8];
    assert_eq!(
        reader.read_image(&mut fs, DRIVER_STORE_PATH, "/System/Drivers/torn", &mut buf),
        Err(DriverImageError::ShortRead)
    );
    // The prefix survives; nothing partial is left behind.
    assert_eq!(buf, alloc::vec![0x11u8]);
}

#[test]
fn driver_image_error_errno_mapping_is_stable() {
    assert_eq!(
        DriverImageError::OutsideStore.to_errno(),
        Errno::PermissionDenied
    );
    assert_eq!(DriverImageError::NotAFile.to_errno(), Errno::OutOfRange);
    assert_eq!(
        DriverImageError::TooLarge.to_errno(),
        Errno::LengthOutOfRange
    );
    assert_eq!(
        DriverImageError::ShortRead.to_errno(),
        Errno::NotImplemented
    );
    assert_eq!(DriverImageError::OutOfMemory.to_errno(), Errno::OutOfMemory);
    assert_eq!(
        DriverImageError::Vfs(VfsError::NotFound).to_errno(),
        Errno::NotFound
    );
    assert_eq!(
        DriverImageError::Vfs(VfsError::PermissionDenied).to_errno(),
        Errno::PermissionDenied
    );
}
