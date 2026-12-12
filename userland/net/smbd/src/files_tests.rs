//! The file worker over a filesystem held in memory: names matched ignoring
//! case, opens admitted before they change anything, listings in pages,
//! deletion on close, and what a client sets kept where the format can.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, Time64};
use tairix_abi::{Errno, FileKind, LeaseLevel, ProcId, LEASE_BREAK_NS};
use tairix_smb::file::create::{Access, CreateAction, Disposition, ShareAccess};
use tairix_smb::file::dir::ListClass;
use tairix_smb::file::lease::{LeaseKey, LeaseState, LeaseVersion};
use tairix_smb::file::name::SharePath;
use tairix_smb::file::notify::Action;
use tairix_smb::file::FileAttributes;
use tairix_smb::server::op::{
    At, Change, Chunk, Copied, FileAnswer, FileOp, FileResult, LeaseAsk, List, Listing,
    NotifyFilter, Open, OpenOptions, Shape,
};
use tairix_smb::server::{Token, TreeAccess};
use tairix_smb::status::NtStatus;

use super::{data, Became, Files, Route};
use crate::frames::{FileKey, FromFiles, ToFiles, VolumeName};
use crate::testing::{MemRef, MemoryFs, ROOM, ROOT, VOLUME};

fn volume() -> VolumeName {
    VolumeName {
        label: String::from("Home"),
        filesystem: String::from("ARXFS"),
        serial: 0xbeef,
    }
}

/// The monotonic time every test stands at, unless it moves on.
fn now() -> Duration64 {
    Duration64::from_secs(1_000)
}

fn session(fs: MemoryFs) -> Files<MemoryFs> {
    let mut files = Files::new(fs);
    let folder = send(
        &mut files,
        ToFiles::Folder {
            tree: 1,
            grantor: ProcId::from_raw([1; 16]),
            handle: 1,
            access: TreeAccess::ReadWrite,
            volume: volume(),
        },
    );
    assert_eq!(
        folder,
        [FromFiles::Folder {
            tree: 1,
            result: Ok(())
        }]
    );
    files
}

/// Hand the worker one of the front's frames: what it answers.
fn send(files: &mut Files<MemoryFs>, frame: ToFiles) -> Vec<FromFiles> {
    files.answer(frame, now());
    files.take_frames()
}

/// The answer to `token` among `frames`.
fn answered(frames: &[FromFiles], token: Token) -> Option<FileResult> {
    frames.iter().find_map(|frame| match frame {
        FromFiles::Done {
            token: done,
            result,
        } if *done == token => Some(result.clone()),
        _ => None,
    })
}

/// Ask `op` under `token` on tree 1, admitting an open as the front would:
/// its answer.
fn run(files: &mut Files<MemoryFs>, token: Token, op: FileOp) -> FileResult {
    let frames = send(files, ToFiles::Op { token, tree: 1, op });
    if let Some(result) = answered(&frames, token) {
        return result;
    }
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame, FromFiles::Admit { token: asked, .. } if *asked == token)),
        "{frames:?}"
    );
    let frames = send(
        files,
        ToFiles::Admitted {
            token,
            result: Ok(()),
        },
    );
    answered(&frames, token).expect("answered once admitted")
}

fn close(files: &mut Files<MemoryFs>, handle: u64, metadata: bool) -> FileResult {
    run(files, 1000 + handle, FileOp::Close { handle, metadata })
}

fn set(files: &mut Files<MemoryFs>, handle: u64, change: &Change) -> FileResult {
    run(
        files,
        2000 + handle,
        FileOp::Set {
            handle,
            change: change.clone(),
        },
    )
}

fn list_next(files: &mut Files<MemoryFs>, list: &List) -> FileResult {
    run(files, 3000 + list.handle, FileOp::List(list.clone()))
}

fn open(handle: u64, path: &str, disposition: Disposition) -> Open {
    Open {
        handle,
        path: SharePath::parse(path).expect("a path"),
        disposition,
        shape: Shape::Any,
        access: Access::READ_DATA
            .with(Access::WRITE_DATA)
            .with(Access::DELETE),
        share: ShareAccess::READ,
        options: OpenOptions::from_bits(0),
        attributes: FileAttributes::from_bits(0),
        allocation: None,
        lease: None,
    }
}

/// Open `request`, admitting it; its answer.
fn opened(files: &mut Files<MemoryFs>, request: &Open) -> FileResult {
    run(files, request.handle, FileOp::Open(request.clone()))
}

fn action(answer: &Result<FileAnswer, NtStatus>) -> Option<CreateAction> {
    match answer {
        Ok(FileAnswer::Opened(opened)) => Some(opened.action),
        _ => None,
    }
}

fn route(files: &Files<MemoryFs>, handle: u64) -> Route<MemRef> {
    files.route(handle, None).expect("a route")
}

#[test]
fn a_file_is_made_written_read_and_closed() {
    let mut files = session(MemoryFs::new(true));
    let made = opened(&mut files, &open(1, "notes.txt", Disposition::Create));
    assert_eq!(action(&made), Some(CreateAction::Created));
    let write = FileOp::Write {
        handle: 1,
        at: At::Offset(0),
        data: b"hello".to_vec(),
    };
    assert_eq!(
        data(files.fs(), &route(&files, 1), &write),
        Ok(FileAnswer::Written(5))
    );
    let append = FileOp::Write {
        handle: 1,
        at: At::End,
        data: b" world".to_vec(),
    };
    data(files.fs(), &route(&files, 1), &append).expect("appended");
    let read = FileOp::Read {
        handle: 1,
        offset: 2,
        length: 100,
    };
    assert_eq!(
        data(files.fs(), &route(&files, 1), &read),
        Ok(FileAnswer::Data(b"llo world".to_vec()))
    );
    assert!(matches!(
        close(&mut files, 1, true),
        Ok(FileAnswer::Closed(Some(_)))
    ));
    assert_eq!(close(&mut files, 1, false), Err(NtStatus::FILE_CLOSED));
    assert_eq!(files.fs().file("notes.txt"), Some(b"hello world".to_vec()));
}

/// Regression: the filesystem standing for the kernel grew a file to any size
/// asked, aborting the process, where the kernel refuses what has no room.
#[test]
fn a_file_past_the_volumes_room_is_refused_as_disk_full() {
    let mut files = session(MemoryFs::new(true));
    opened(&mut files, &open(1, "big", Disposition::Create)).expect("made");
    for size in [ROOM + 1, i64::MAX as u64, u64::MAX] {
        assert_eq!(
            set(&mut files, 1, &Change::EndOfFile(size)),
            Err(NtStatus::DISK_FULL)
        );
        let write = FileOp::Write {
            handle: 1,
            at: At::Offset(size - 4),
            data: b"four".to_vec(),
        };
        assert_eq!(
            data(files.fs(), &route(&files, 1), &write),
            Err(NtStatus::DISK_FULL)
        );
    }
    set(&mut files, 1, &Change::EndOfFile(ROOM)).expect("as long as the room");
    assert_eq!(
        files.fs().file("big").as_deref().map(<[u8]>::len),
        usize::try_from(ROOM).ok()
    );
}

#[test]
fn names_are_matched_ignoring_case_and_kept_as_made() {
    let fs = MemoryFs::new(true);
    fs.put("Reports", FileKind::Directory, b"");
    fs.put("Reports/Q1 Summary.DOCX", FileKind::Regular, b"q1");
    let mut files = session(fs);
    let found = opened(
        &mut files,
        &open(1, "reports\\q1 summary.docx", Disposition::OpenIf),
    );
    assert_eq!(action(&found), Some(CreateAction::Opened), "not made again");
    assert_eq!(
        opened(
            &mut files,
            &open(2, "REPORTS\\Q1 SUMMARY.docx", Disposition::Create)
        ),
        Err(NtStatus::OBJECT_NAME_COLLISION)
    );
    let made = opened(
        &mut files,
        &open(3, "reports\\Q2.docx", Disposition::Create),
    );
    assert_eq!(action(&made), Some(CreateAction::Created));
    assert!(
        files.fs().file("Reports/Q2.docx").is_some(),
        "made in the directory as it is spelled"
    );
    assert_eq!(
        opened(&mut files, &open(4, "missing\\file", Disposition::OpenIf)),
        Err(NtStatus::OBJECT_PATH_NOT_FOUND)
    );
}

#[test]
fn an_open_changes_nothing_until_it_is_admitted() {
    let fs = MemoryFs::new(true);
    fs.put("db", FileKind::Regular, b"precious");
    let mut files = session(fs);
    let request = open(1, "db", Disposition::OverwriteIf);
    let asked = send(
        &mut files,
        ToFiles::Op {
            token: 1,
            tree: 1,
            op: FileOp::Open(request.clone()),
        },
    );
    let [FromFiles::Admit { key, share, .. }] = asked[..] else {
        panic!("asks to be admitted: {asked:?}");
    };
    assert_eq!(key.volume, VOLUME);
    assert_eq!(share, ShareAccess::READ);
    let refused = send(
        &mut files,
        ToFiles::Admitted {
            token: 1,
            result: Err(NtStatus::SHARING_VIOLATION),
        },
    );
    assert_eq!(
        answered(&refused, 1),
        Some(Err(NtStatus::SHARING_VIOLATION))
    );
    assert_eq!(
        files.fs().file("db"),
        Some(b"precious".to_vec()),
        "nothing truncated"
    );
    assert_eq!(files.open_count(), 0);
    let replaced = opened(&mut files, &request);
    assert_eq!(action(&replaced), Some(CreateAction::Overwritten));
    assert_eq!(files.fs().file("db"), Some(Vec::new()));
    let stray = send(
        &mut files,
        ToFiles::Admitted {
            token: 9,
            result: Ok(()),
        },
    );
    assert_eq!(
        answered(&stray, 9),
        Some(Err(NtStatus::INVALID_PARAMETER)),
        "no open waits under that token"
    );
}

#[test]
fn each_disposition_and_shape_answers_as_windows_does() {
    let fs = MemoryFs::new(true);
    fs.put("dir", FileKind::Directory, b"");
    fs.put("file", FileKind::Regular, b"x");
    let mut files = session(fs);
    assert_eq!(
        opened(&mut files, &open(1, "absent", Disposition::Open)),
        Err(NtStatus::OBJECT_NAME_NOT_FOUND)
    );
    assert_eq!(
        opened(&mut files, &open(1, "absent", Disposition::Overwrite)),
        Err(NtStatus::OBJECT_NAME_NOT_FOUND)
    );
    let superseded = opened(&mut files, &open(1, "file", Disposition::Supersede));
    assert_eq!(action(&superseded), Some(CreateAction::Superseded));
    let as_directory = Open {
        shape: Shape::Directory,
        ..open(2, "file", Disposition::Open)
    };
    assert_eq!(
        opened(&mut files, &as_directory),
        Err(NtStatus::NOT_A_DIRECTORY)
    );
    let as_file = Open {
        shape: Shape::File,
        ..open(3, "dir", Disposition::Open)
    };
    assert_eq!(
        opened(&mut files, &as_file),
        Err(NtStatus::FILE_IS_A_DIRECTORY)
    );
    assert_eq!(
        opened(&mut files, &open(4, "dir", Disposition::OverwriteIf)),
        Err(NtStatus::FILE_IS_A_DIRECTORY)
    );
    let made_dir = Open {
        shape: Shape::Directory,
        ..open(5, "dir\\sub", Disposition::Create)
    };
    assert_eq!(
        action(&opened(&mut files, &made_dir)),
        Some(CreateAction::Created)
    );
    let root = opened(&mut files, &open(6, "", Disposition::Open));
    assert!(
        matches!(&root, Ok(FileAnswer::Opened(opened))
            if opened.metadata.attributes.contains(FileAttributes::DIRECTORY)),
        "the share's own folder"
    );
}

#[test]
fn a_file_deleted_on_close_goes_and_a_full_directory_refuses_it() {
    let fs = MemoryFs::new(true);
    fs.put("full", FileKind::Directory, b"");
    fs.put("full/child", FileKind::Regular, b"");
    fs.put("temp", FileKind::Regular, b"t");
    let mut files = session(fs);
    let doomed = Open {
        options: OpenOptions::DELETE_ON_CLOSE,
        ..open(1, "temp", Disposition::Open)
    };
    opened(&mut files, &doomed).expect("opened");
    close(&mut files, 1, false).expect("closed");
    assert_eq!(files.fs().file("temp"), None);
    let directory = Open {
        shape: Shape::Directory,
        ..open(2, "full", Disposition::Open)
    };
    opened(&mut files, &directory).expect("opened");
    assert_eq!(
        set(&mut files, 2, &Change::Disposition(true)),
        Err(NtStatus::DIRECTORY_NOT_EMPTY)
    );
    opened(&mut files, &open(3, "full\\child", Disposition::Open)).expect("opened");
    set(&mut files, 3, &Change::Disposition(true)).expect("marked");
    set(&mut files, 3, &Change::Disposition(false)).expect("and unmarked");
    close(&mut files, 3, false).expect("closed");
    assert!(files.fs().file("full/child").is_some(), "unmarked, kept");
}

fn listing(files: &mut Files<MemoryFs>, list: &List) -> Listing {
    match list_next(files, list) {
        Ok(FileAnswer::Listing(listing)) => listing,
        other => panic!("{other:?}"),
    }
}

fn names(listing: &Listing) -> Vec<&str> {
    listing
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect()
}

#[test]
fn a_listing_pages_through_its_directory_with_its_pattern() {
    let fs = MemoryFs::new(true);
    fs.put("d", FileKind::Directory, b"");
    for name in ["a.txt", "b.jpg", "c.TXT", "d.txt", ".hidden.txt"] {
        fs.put(&alloc::format!("d/{name}"), FileKind::Regular, b"x");
    }
    let mut files = session(fs);
    let directory = Open {
        shape: Shape::Directory,
        access: Access::READ_DATA,
        ..open(1, "d", Disposition::Open)
    };
    opened(&mut files, &directory).expect("opened");
    let class = ListClass::BothDirectory;
    let page = class.entry_len(".hidden.txt") + class.entry_len("a.txt");
    let mut list = List {
        handle: 1,
        pattern: String::from("*"),
        restart: true,
        single: false,
        class,
        max_bytes: 1 << 16,
    };
    let all = listing(&mut files, &list);
    assert_eq!(
        names(&all),
        [".", "..", ".hidden.txt", "a.txt", "b.jpg", "c.TXT", "d.txt"]
    );
    assert!(all.entries[2]
        .metadata
        .attributes
        .contains(FileAttributes::HIDDEN));
    assert!(!all.entries[3]
        .metadata
        .attributes
        .contains(FileAttributes::HIDDEN));
    list.restart = false;
    let ended = listing(&mut files, &list);
    assert!(
        ended.entries.is_empty() && !ended.no_match,
        "ended, having matched"
    );
    list.restart = true;
    list.pattern = String::from("*.txt");
    list.max_bytes = page;
    let first = listing(&mut files, &list);
    assert_eq!(names(&first), [".hidden.txt", "a.txt"]);
    list.restart = false;
    let second = listing(&mut files, &list);
    assert_eq!(names(&second), ["c.TXT", "d.txt"], "matched ignoring case");
    assert!(listing(&mut files, &list).entries.is_empty());
    list.restart = true;
    list.pattern = String::from("*.png");
    let none = listing(&mut files, &list);
    assert!(
        none.entries.is_empty() && none.no_match,
        "nothing matched at all"
    );
    list.pattern = String::from("*");
    list.single = true;
    assert_eq!(names(&listing(&mut files, &list)), ["."]);
    list.single = false;
    list.max_bytes = 8;
    assert_eq!(
        list_next(&mut files, &list),
        Err(NtStatus::INFO_LENGTH_MISMATCH)
    );
}

#[test]
fn times_attributes_and_a_creation_time_are_kept_and_reported() {
    let fs = MemoryFs::new(true);
    fs.put("f", FileKind::Regular, b"x");
    let mut files = session(fs);
    opened(&mut files, &open(1, "f", Disposition::Open)).expect("opened");
    let created = Time64::from_secs(-86_400);
    let written = Time64::from_secs(4_102_444_800);
    set(
        &mut files,
        1,
        &Change::Basic {
            created: Some(created),
            accessed: None,
            written: Some(written),
            changed: None,
            attributes: Some(FileAttributes::HIDDEN.with(FileAttributes::TEMPORARY)),
        },
    )
    .expect("set");
    let Ok(FileAnswer::Metadata(metadata)) =
        data(files.fs(), &route(&files, 1), &FileOp::Stat { handle: 1 })
    else {
        panic!("metadata");
    };
    assert_eq!(metadata.created, created);
    assert_eq!(metadata.written, written);
    assert_eq!(
        metadata.attributes,
        FileAttributes::HIDDEN,
        "kept what it can keep, nothing more"
    );
    let mut bare = session(MemoryFs::new(false));
    bare.fs().put("f", FileKind::Regular, b"x");
    opened(&mut bare, &open(1, "f", Disposition::Open)).expect("opened");
    assert_eq!(
        set(
            &mut bare,
            1,
            &Change::Basic {
                created: None,
                accessed: None,
                written: None,
                changed: None,
                attributes: Some(FileAttributes::READONLY),
            },
        ),
        Err(NtStatus::NOT_SUPPORTED),
        "a format that keeps no attributes says so"
    );
}

#[test]
fn a_rename_moves_the_opens_beneath_it_too() {
    let fs = MemoryFs::new(true);
    fs.put("a", FileKind::Directory, b"");
    fs.put("a/f", FileKind::Regular, b"x");
    let mut files = session(fs);
    let directory = Open {
        shape: Shape::Directory,
        ..open(1, "a", Disposition::Open)
    };
    opened(&mut files, &directory).expect("opened");
    opened(&mut files, &open(2, "a\\f", Disposition::Open)).expect("opened");
    set(
        &mut files,
        1,
        &Change::Rename {
            to: SharePath::parse("b").expect("a path"),
            replace: false,
        },
    )
    .expect("renamed");
    set(&mut files, 2, &Change::Disposition(true)).expect("marked");
    close(&mut files, 2, false).expect("closed");
    assert_eq!(files.fs().file("b/f"), None, "deleted where it went");
    let taken = set(
        &mut files,
        1,
        &Change::Rename {
            to: SharePath::parse("b").expect("a path"),
            replace: false,
        },
    );
    assert!(taken.is_ok(), "a rename onto its own name");
    set(
        &mut files,
        1,
        &Change::Rename {
            to: SharePath::parse("B").expect("a path"),
            replace: false,
        },
    )
    .expect("a change of case");
    assert_eq!(files.fs().names(ROOT), ["B"]);
}

#[test]
fn a_link_replaces_only_when_asked() {
    let fs = MemoryFs::new(true);
    fs.put("one", FileKind::Regular, b"1");
    fs.put("two", FileKind::Regular, b"2");
    let mut files = session(fs);
    opened(&mut files, &open(1, "one", Disposition::Open)).expect("opened");
    let to_two = |replace| Change::Link {
        to: SharePath::parse("two").expect("a path"),
        replace,
    };
    assert_eq!(
        set(&mut files, 1, &to_two(false)),
        Err(NtStatus::OBJECT_NAME_COLLISION)
    );
    set(&mut files, 1, &to_two(true)).expect("linked");
    assert_eq!(files.fs().file("two"), Some(b"1".to_vec()));
}

#[test]
fn ranges_zeroing_and_server_side_copies_work_on_the_bytes() {
    let fs = MemoryFs::new(true);
    fs.put("src", FileKind::Regular, b"abcdefgh");
    fs.put("dst", FileKind::Regular, b"");
    let mut files = session(fs);
    opened(&mut files, &open(1, "src", Disposition::Open)).expect("opened");
    opened(&mut files, &open(2, "dst", Disposition::Open)).expect("opened");
    let copy = FileOp::Copy {
        source: 1,
        target: 2,
        chunks: Vec::from([
            Chunk {
                source: 0,
                target: 4,
                length: 4,
            },
            Chunk {
                source: 6,
                target: 0,
                length: 4,
            },
        ]),
    };
    let both = files.route(1, Some(2)).expect("a route");
    assert_eq!(
        data(files.fs(), &both, &copy),
        Ok(FileAnswer::Copied(Copied {
            chunks: 1,
            partial: 2,
            total: 6
        })),
        "the second chunk ran out of source"
    );
    assert_eq!(files.fs().file("dst"), Some(b"gh\0\0abcd".to_vec()));
    let zero = FileOp::Zero {
        handle: 1,
        offset: 2,
        end: 4,
    };
    data(files.fs(), &route(&files, 1), &zero).expect("zeroed");
    let ranges = FileOp::Allocated {
        handle: 1,
        offset: 0,
        length: u64::MAX,
        max: 8,
    };
    assert_eq!(
        data(files.fs(), &route(&files, 1), &ranges),
        Ok(FileAnswer::Ranges(Vec::from([(0, 2), (4, 4)])))
    );
}

#[test]
fn the_most_access_follows_what_the_account_may_do() {
    let fs = MemoryFs::new(true);
    fs.put("locked", FileKind::Regular, b"x");
    fs.deny_writes(b"locked");
    let mut files = session(fs);
    let most = Open {
        access: Access::from_bits(0),
        options: OpenOptions::MAXIMUM_ALLOWED.with(OpenOptions::MAXIMAL_ACCESS),
        ..open(1, "locked", Disposition::Open)
    };
    let Ok(FileAnswer::Opened(answer)) = opened(&mut files, &most) else {
        panic!("opened");
    };
    assert!(answer.granted.contains(Access::READ_DATA));
    assert!(!answer.granted.intersects(Access::WRITE_DATA));
    assert!(
        answer.granted.contains(Access::DELETE),
        "its folder is writable"
    );
    assert_eq!(answer.maximal_access, Some(answer.granted));
}

#[test]
fn a_tree_closing_closes_its_opens_as_closes_do() {
    let fs = MemoryFs::new(true);
    fs.put("temp", FileKind::Regular, b"t");
    let mut files = session(fs);
    let doomed = Open {
        options: OpenOptions::DELETE_ON_CLOSE,
        ..open(1, "temp", Disposition::Open)
    };
    opened(&mut files, &doomed).expect("opened");
    send(&mut files, ToFiles::TreeClosed { tree: 1 });
    assert_eq!(files.open_count(), 0);
    assert_eq!(files.fs().file("temp"), None);
    assert_eq!(
        opened(&mut files, &open(2, "x", Disposition::OpenIf)),
        Err(NtStatus::NETWORK_NAME_DELETED)
    );
}

#[test]
fn a_volume_is_described_as_the_front_named_it() {
    let fs = MemoryFs::new(true);
    fs.put("f", FileKind::Regular, b"x");
    let mut files = session(fs);
    opened(&mut files, &open(1, "f", Disposition::Open)).expect("opened");
    let Ok(FileAnswer::Volume(volume)) = data(
        files.fs(),
        &route(&files, 1),
        &FileOp::StatVolume { handle: 1 },
    ) else {
        panic!("a volume");
    };
    assert_eq!(volume.label, "Home");
    assert_eq!(volume.serial, 0xbeef);
    assert_eq!(
        (
            volume.total_units,
            volume.free_units,
            volume.available_units
        ),
        (1000, 500, 400)
    );
    assert!(!volume.case_sensitive);
    assert!(!volume.read_only);
}

const RWH: LeaseState = LeaseState::ALL;
const RH: LeaseState = LeaseState::READ.with(LeaseState::HANDLE);
const RW_DATA: Access = Access::READ_DATA.with(Access::WRITE_DATA);

fn key(of: u8) -> LeaseKey {
    [of; 16]
}

fn leased(handle: u64, path: &str, access: Access, lease: u8, state: LeaseState) -> Open {
    Open {
        access,
        share: ShareAccess::READ
            .with(ShareAccess::WRITE)
            .with(ShareAccess::DELETE),
        lease: Some(LeaseAsk {
            key: key(lease),
            state,
            parent: None,
            epoch: 1,
            version: LeaseVersion::Two,
        }),
        ..open(handle, path, Disposition::Open)
    }
}

/// The lease an open's answer grants.
fn granted(answer: &FileResult) -> LeaseState {
    match answer {
        Ok(FileAnswer::Opened(opened)) => opened.lease.expect("a lease answered").state,
        other => panic!("{other:?}"),
    }
}

fn level(bits: u32) -> LeaseLevel {
    LeaseLevel::from_bits(bits).expect("a level")
}

fn ack(files: &mut Files<MemoryFs>, token: Token, of: u8, state: LeaseState) -> Vec<FromFiles> {
    send(
        files,
        ToFiles::Op {
            token,
            tree: 1,
            op: FileOp::LeaseAck {
                key: key(of),
                state,
            },
        },
    )
}

fn breaks(frames: &[FromFiles]) -> Vec<(LeaseKey, LeaseState, LeaseState, bool)> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            FromFiles::Break { notice } => {
                Some((notice.key, notice.current, notice.new, notice.ack_required))
            }
            _ => None,
        })
        .collect()
}

fn later(secs: i64) -> Duration64 {
    now().saturating_add(Duration64::from_secs(secs))
}

#[test]
fn a_lease_rides_on_a_kernel_lease_its_open_can_carry() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    fs.put("notes", FileKind::Regular, b"n");
    let mut files = session(fs);
    let answer = opened(&mut files, &leased(1, "doc", RW_DATA, 1, RWH));
    assert_eq!(granted(&answer), RWH);
    assert_eq!(files.fs().leased("doc"), level(7));
    let answer = opened(&mut files, &leased(2, "notes", Access::READ_DATA, 2, RWH));
    assert_eq!(
        granted(&answer),
        RH,
        "an open that only reads caches no writes"
    );
    assert_eq!(files.fs().leased("notes"), LeaseLevel::READ_HANDLE);
    let answer = opened(&mut files, &leased(3, "doc", RW_DATA, 1, RH));
    assert_eq!(
        granted(&answer),
        RWH,
        "the key holds what it held; asking less lowers nothing"
    );
}

#[test]
fn another_key_of_the_session_waits_for_its_break_as_another_process_would() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    let mut files = session(fs);
    opened(&mut files, &leased(1, "doc", RW_DATA, 1, RWH)).expect("opened");
    let frames = send(
        &mut files,
        ToFiles::Op {
            token: 2,
            tree: 1,
            op: FileOp::Open(leased(2, "doc", Access::READ_DATA, 2, LeaseState::READ)),
        },
    );
    assert_eq!(
        breaks(&frames),
        [(key(1), RWH, RH, true)],
        "a reader takes write caching"
    );
    assert!(frames.contains(&FromFiles::Pending { token: 2 }));
    assert!(answered(&frames, 2).is_none());
    let frames = ack(&mut files, 50, 1, RH);
    assert_eq!(answered(&frames, 50), Some(Ok(FileAnswer::LeaseAcked(RH))));
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame, FromFiles::Admit { token: 2, .. })),
        "{frames:?}"
    );
    assert_eq!(files.fs().leased("doc"), LeaseLevel::READ_HANDLE);
    let done = send(
        &mut files,
        ToFiles::Admitted {
            token: 2,
            result: Ok(()),
        },
    );
    let answer = answered(&done, 2).expect("answered");
    assert_eq!(
        granted(&answer),
        LeaseState::from_bits(0),
        "beside a writer, no caching"
    );
}

#[test]
fn the_kernel_breaking_a_lease_tells_its_client_and_the_answer_lowers_it() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    let mut files = session(fs);
    opened(&mut files, &leased(1, "doc", RW_DATA, 1, RWH)).expect("opened");
    files.fs().break_lease("doc", LeaseLevel::READ);
    files.kernel_breaks(now());
    let frames = files.take_frames();
    assert_eq!(breaks(&frames), [(key(1), RWH, LeaseState::READ, true)]);
    assert_eq!(files.deadline(), Some(later(35)));
    assert_eq!(
        ack(&mut files, 51, 1, RWH)[..],
        [FromFiles::Done {
            token: 51,
            result: Err(NtStatus::REQUEST_NOT_ACCEPTED)
        }]
    );
    ack(&mut files, 52, 1, LeaseState::READ);
    assert_eq!(
        files.fs().leased("doc"),
        LeaseLevel::READ,
        "lowered as the client did"
    );
    assert_eq!(files.deadline(), None);
}

#[test]
fn a_break_left_unacknowledged_or_forced_takes_the_lease_back() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    fs.put("other", FileKind::Regular, b"o");
    let mut files = session(fs);
    opened(&mut files, &leased(1, "doc", RW_DATA, 1, RWH)).expect("opened");
    files.fs().break_lease("doc", LeaseLevel::READ);
    files.kernel_breaks(now());
    files.take_frames();
    files.tick(later(34));
    assert_eq!(files.fs().leased("doc"), level(7), "not before its bound");
    files.tick(later(35));
    assert_eq!(files.fs().leased("doc"), LeaseLevel::NONE);
    assert_eq!(
        answered(&ack(&mut files, 53, 1, LeaseState::READ), 53),
        Some(Err(NtStatus::UNSUCCESSFUL)),
        "too late"
    );

    opened(&mut files, &leased(2, "other", RW_DATA, 2, RWH)).expect("opened");
    files.fs().force_lease("other", LeaseLevel::READ);
    files.kernel_breaks(now());
    assert_eq!(
        files.fs().leased("other"),
        LeaseLevel::NONE,
        "a break the kernel ran out"
    );
    assert_eq!(
        answered(&ack(&mut files, 54, 2, LeaseState::READ), 54),
        Some(Err(NtStatus::UNSUCCESSFUL))
    );
}

#[test]
fn an_open_another_processs_lease_holds_back_waits_for_room_then_its_bound() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    let mut files = session(fs);
    files.fs().foreign_lease("doc", LeaseLevel::READ_WRITE);
    let frames = send(
        &mut files,
        ToFiles::Op {
            token: 1,
            tree: 1,
            op: FileOp::Open(open(1, "doc", Disposition::Open)),
        },
    );
    assert_eq!(frames, [FromFiles::Pending { token: 1 }]);
    let rooms: Vec<(u64, u32, LeaseLevel)> = files.rooms().collect();
    let [(room, _, LeaseLevel::NONE)] = rooms[..] else {
        panic!("a writer waits for every caching to go: {rooms:?}");
    };
    files.room_ready(room, now());
    assert_eq!(
        files.take_frames(),
        [],
        "still held back: asked again, waiting again"
    );
    let rooms: Vec<(u64, u32, LeaseLevel)> = files.rooms().collect();
    assert_eq!(rooms.len(), 1);
    assert_eq!(
        files.deadline(),
        Some(now().saturating_add(Duration64::from_nanos(LEASE_BREAK_NS)))
    );
    files.fs().foreign_lease("doc", LeaseLevel::NONE);
    files.tick(later(35));
    let frames = files.take_frames();
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame, FromFiles::Admit { token: 1, .. })),
        "the bound asked again: {frames:?}"
    );
    assert_eq!(files.rooms().count(), 0);
}

#[test]
fn a_cancelled_held_back_open_lets_its_lease_key_go() {
    let fs = MemoryFs::new(true);
    fs.put("doc", FileKind::Regular, b"d");
    fs.put("other", FileKind::Regular, b"o");
    let mut files = session(fs);
    files.fs().foreign_lease("doc", LeaseLevel::READ_WRITE);
    send(
        &mut files,
        ToFiles::Op {
            token: 1,
            tree: 1,
            op: FileOp::Open(leased(1, "doc", RW_DATA, 7, RWH)),
        },
    );
    let cancelled = send(&mut files, ToFiles::Cancel { token: 1 });
    assert_eq!(answered(&cancelled, 1), Some(Err(NtStatus::CANCELLED)));
    assert_eq!(files.rooms().count(), 0);
    let answer = opened(&mut files, &leased(2, "other", RW_DATA, 7, RWH));
    assert_eq!(granted(&answer), RWH, "the key names no file now");
    assert_eq!(
        opened(&mut files, &leased(3, "doc", RW_DATA, 7, RWH)),
        Err(NtStatus::INVALID_PARAMETER),
        "and then one file only"
    );
}

#[test]
fn a_delete_on_close_waits_for_another_processs_handle_caching() {
    let fs = MemoryFs::new(true);
    fs.put("temp", FileKind::Regular, b"t");
    let mut files = session(fs);
    let doomed = Open {
        options: OpenOptions::DELETE_ON_CLOSE,
        ..open(1, "temp", Disposition::Open)
    };
    opened(&mut files, &doomed).expect("opened");
    files.fs().foreign_lease("temp", LeaseLevel::READ_HANDLE);
    let frames = send(
        &mut files,
        ToFiles::Op {
            token: 9,
            tree: 1,
            op: FileOp::Close {
                handle: 1,
                metadata: false,
            },
        },
    );
    assert_eq!(frames, [FromFiles::Pending { token: 9 }]);
    assert!(files.fs().file("temp").is_some());
    let (room, _, within) = files.rooms().next().expect("a room");
    assert_eq!(
        within,
        LeaseLevel::READ_WRITE,
        "an unlink takes the handle caching only"
    );
    files.fs().foreign_lease("temp", LeaseLevel::READ);
    files.room_ready(room, now());
    assert_eq!(
        answered(&files.take_frames(), 9),
        Some(Ok(FileAnswer::Closed(None)))
    );
    assert_eq!(files.fs().file("temp"), None);
}

#[test]
fn a_rename_breaks_the_handle_caching_of_the_sessions_other_keys() {
    let fs = MemoryFs::new(true);
    fs.put("a", FileKind::Regular, b"x");
    let mut files = session(fs);
    opened(&mut files, &leased(1, "a", Access::READ_DATA, 1, RH)).expect("opened");
    let deleting = Open {
        access: Access::DELETE,
        ..open(2, "a", Disposition::Open)
    };
    opened(&mut files, &deleting).expect("an open reaching no data breaks nothing");
    let rename = FileOp::Set {
        handle: 2,
        change: Change::Rename {
            to: SharePath::parse("b").expect("a path"),
            replace: false,
        },
    };
    let frames = send(
        &mut files,
        ToFiles::Op {
            token: 5,
            tree: 1,
            op: rename,
        },
    );
    assert_eq!(breaks(&frames), [(key(1), RH, LeaseState::READ, true)]);
    assert!(frames.contains(&FromFiles::Pending { token: 5 }));
    assert_eq!(files.fs().names(ROOT), ["a"]);
    let frames = ack(&mut files, 6, 1, LeaseState::READ);
    assert_eq!(answered(&frames, 5), Some(Ok(FileAnswer::Done)));
    assert_eq!(files.fs().names(ROOT), ["b"]);
}

#[test]
fn the_fronts_asking_breaks_handle_caching_and_is_answered_once_none_is_held() {
    let fs = MemoryFs::new(true);
    fs.put("f", FileKind::Regular, b"x");
    fs.put("g", FileKind::Regular, b"y");
    let mut files = session(fs);
    opened(&mut files, &leased(1, "f", Access::READ_DATA, 1, RH)).expect("opened");
    let file = |path: &str| FileKey {
        volume: VOLUME,
        node: files.fs().walk(ROOT, path.as_bytes()).expect("a node"),
    };
    let (f, g) = (file("f"), file("g"));
    let frames = send(&mut files, ToFiles::BreakHandles { file: g, ticket: 4 });
    assert_eq!(
        frames,
        [FromFiles::HandlesBroken { ticket: 4 }],
        "nothing held on it"
    );
    let frames = send(&mut files, ToFiles::BreakHandles { file: f, ticket: 5 });
    assert_eq!(breaks(&frames), [(key(1), RH, LeaseState::READ, true)]);
    assert!(!frames.contains(&FromFiles::HandlesBroken { ticket: 5 }));
    let frames = ack(&mut files, 6, 1, LeaseState::READ);
    assert!(
        frames.contains(&FromFiles::HandlesBroken { ticket: 5 }),
        "{frames:?}"
    );
}

#[test]
fn a_file_the_account_does_not_own_or_another_process_holds_caps_the_lease() {
    let fs = MemoryFs::new(true);
    fs.put("theirs", FileKind::Regular, b"t");
    fs.put("shared", FileKind::Regular, b"s");
    let mut files = session(fs);
    files.fs().refuse_leases(Some(Errno::PermissionDenied));
    let answer = opened(&mut files, &leased(1, "theirs", RW_DATA, 1, RWH));
    assert_eq!(granted(&answer), LeaseState::from_bits(0));
    assert_eq!(files.fs().leased("theirs"), LeaseLevel::NONE);
    files.fs().refuse_leases(None);
    files.fs().open_elsewhere("shared", LeaseLevel::READ_HANDLE);
    let answer = opened(&mut files, &leased(2, "shared", RW_DATA, 2, RWH));
    assert_eq!(
        granted(&answer),
        RH,
        "the most another process's open leaves"
    );
}

#[test]
fn a_refused_admission_removes_a_file_the_open_made_and_the_last_close_ends_the_lease() {
    let fs = MemoryFs::new(true);
    fs.put("kept", FileKind::Regular, b"k");
    let mut files = session(fs);
    let make = Open {
        lease: leased(1, "new", RW_DATA, 1, RWH).lease,
        ..open(1, "new", Disposition::Create)
    };
    send(
        &mut files,
        ToFiles::Op {
            token: 1,
            tree: 1,
            op: FileOp::Open(make.clone()),
        },
    );
    let refused = send(
        &mut files,
        ToFiles::Admitted {
            token: 1,
            result: Err(NtStatus::SHARING_VIOLATION),
        },
    );
    assert_eq!(
        answered(&refused, 1),
        Some(Err(NtStatus::SHARING_VIOLATION))
    );
    assert_eq!(
        files.fs().file("new"),
        None,
        "an open refused leaves nothing it made"
    );
    let answer = opened(&mut files, &make);
    assert_eq!(granted(&answer), RWH, "the key went with the refused open");
    opened(&mut files, &leased(2, "new", RW_DATA, 1, RWH)).expect("opened");
    close(&mut files, 1, false).expect("closed");
    assert_eq!(
        files.fs().leased("new"),
        level(7),
        "one open of the key is left"
    );
    close(&mut files, 2, false).expect("closed");
    assert_eq!(files.fs().leased("new"), LeaseLevel::NONE);
}

fn folder(handle: u64, path: &str) -> Open {
    Open {
        shape: Shape::Directory,
        access: Access::READ_DATA,
        ..open(handle, path, Disposition::Open)
    }
}

fn watch(
    files: &mut Files<MemoryFs>,
    token: Token,
    handle: u64,
    filter: NotifyFilter,
    tree: bool,
) -> Vec<FromFiles> {
    send(
        files,
        ToFiles::Op {
            token,
            tree: 1,
            op: FileOp::Notify {
                handle,
                filter,
                tree,
                length: 4096,
            },
        },
    )
}

/// Every folder a watch follows, by id in the order followed.
fn followed(files: &Files<MemoryFs>) -> Vec<u64> {
    let mut ids: Vec<u64> = files.watched_folders().map(|(id, _)| id).collect();
    ids.sort_unstable();
    ids
}

fn changes(frames: &[FromFiles], token: Token) -> Vec<(Action, String)> {
    match answered(frames, token) {
        Some(Ok(FileAnswer::Changes(changes))) => changes
            .into_iter()
            .map(|change| {
                (
                    change.action.expect("an action"),
                    String::from(change.path.as_str()),
                )
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

const NAMES: NotifyFilter = NotifyFilter::FILE_NAME.with(NotifyFilter::DIR_NAME);

#[test]
fn a_watch_answers_with_what_changed_and_holds_changes_between_requests() {
    let fs = MemoryFs::new(true);
    fs.put("docs", FileKind::Directory, b"");
    let mut files = session(fs);
    opened(&mut files, &folder(1, "docs")).expect("opened");
    let filter = NAMES.with(NotifyFilter::LAST_WRITE);
    assert_eq!(
        watch(&mut files, 10, 1, filter, false),
        [],
        "waits for a change"
    );
    let [root] = followed(&files)[..] else {
        panic!("one folder followed");
    };
    files
        .fs()
        .notice("docs", "new.txt", Became::Arrived, Some(false));
    files
        .fs()
        .notice("docs", "old.txt", Became::Changed, Some(false));
    files.folder_changed(root);
    assert_eq!(
        changes(&files.take_frames(), 10),
        [
            (Action::Added, String::from("new.txt")),
            (Action::Modified, String::from("old.txt"))
        ]
    );
    files.fs().notice("docs", "gone.txt", Became::Gone, None);
    files.folder_changed(root);
    assert_eq!(files.take_frames(), [], "held for the next request");
    assert_eq!(
        changes(&watch(&mut files, 11, 1, filter, false), 11),
        [(Action::Removed, String::from("gone.txt"))]
    );
    watch(&mut files, 12, 1, NotifyFilter::FILE_NAME, false);
    files
        .fs()
        .notice("docs", "touched", Became::Changed, Some(false));
    files
        .fs()
        .notice("docs", "sub", Became::Arrived, Some(true));
    files.folder_changed(root);
    assert_eq!(
        files.take_frames(),
        [],
        "neither a file's name nor in its filter"
    );
    files
        .fs()
        .notice("docs", "made", Became::Arrived, Some(false));
    files.folder_changed(root);
    assert_eq!(
        changes(&files.take_frames(), 12),
        [(Action::Added, String::from("made"))]
    );
}

#[test]
fn a_watch_ends_cancelled_cleaned_up_or_with_its_folder() {
    let fs = MemoryFs::new(true);
    fs.put("docs", FileKind::Directory, b"");
    fs.put("other", FileKind::Directory, b"");
    fs.put("file", FileKind::Regular, b"");
    let mut files = session(fs);
    opened(&mut files, &folder(1, "docs")).expect("opened");
    watch(&mut files, 20, 1, NAMES, false);
    let cancelled = send(&mut files, ToFiles::Cancel { token: 20 });
    assert_eq!(answered(&cancelled, 20), Some(Err(NtStatus::CANCELLED)));
    watch(&mut files, 21, 1, NAMES, false);
    let closing = send(
        &mut files,
        ToFiles::Op {
            token: 9,
            tree: 1,
            op: FileOp::Close {
                handle: 1,
                metadata: false,
            },
        },
    );
    assert_eq!(answered(&closing, 21), Some(Err(NtStatus::NOTIFY_CLEANUP)));
    assert_eq!(answered(&closing, 9), Some(Ok(FileAnswer::Closed(None))));
    assert!(
        followed(&files).is_empty(),
        "nothing followed for a closed folder"
    );
    opened(&mut files, &folder(2, "other")).expect("opened");
    watch(&mut files, 22, 2, NAMES, false);
    files.fs().folder_gone("other");
    let [root] = followed(&files)[..] else {
        panic!("one folder followed");
    };
    files.folder_changed(root);
    assert_eq!(
        answered(&files.take_frames(), 22),
        Some(Err(NtStatus::DELETE_PENDING))
    );
    opened(&mut files, &open(3, "file", Disposition::Open)).expect("opened");
    assert_eq!(
        answered(&watch(&mut files, 23, 3, NAMES, false), 23),
        Some(Err(NtStatus::INVALID_PARAMETER)),
        "only a folder is watched"
    );
}

#[test]
fn a_tree_watch_follows_the_folders_beneath_and_ones_made_later() {
    let fs = MemoryFs::new(true);
    fs.put("top", FileKind::Directory, b"");
    fs.put("top/a", FileKind::Directory, b"");
    fs.put("top/a/b", FileKind::Directory, b"");
    fs.put("top/a/b/f", FileKind::Regular, b"");
    let mut files = session(fs);
    opened(&mut files, &folder(1, "top")).expect("opened");
    watch(&mut files, 30, 1, NAMES, true);
    let ids = followed(&files);
    assert_eq!(ids.len(), 3, "top, a and a/b");
    files
        .fs()
        .notice("top/a/b", "deep.txt", Became::Arrived, Some(false));
    files.folder_changed(ids[2]);
    assert_eq!(
        changes(&files.take_frames(), 30),
        [(Action::Added, String::from("a\\b\\deep.txt"))]
    );
    files.fs().put("top/c", FileKind::Directory, b"");
    files.fs().notice("top", "c", Became::Arrived, Some(true));
    watch(&mut files, 31, 1, NAMES, true);
    files.folder_changed(ids[0]);
    assert_eq!(
        changes(&files.take_frames(), 31),
        [(Action::Added, String::from("c"))]
    );
    assert_eq!(followed(&files).len(), 4, "a folder made later is followed");
    files.fs().notice("top", "a", Became::Gone, None);
    files.folder_changed(ids[0]);
    assert_eq!(
        followed(&files).len(),
        2,
        "a folder gone takes those beneath with it"
    );
}

#[test]
fn a_change_too_deep_to_follow_asks_the_client_to_read_the_tree_again() {
    let fs = MemoryFs::new(true);
    fs.put("top", FileKind::Directory, b"");
    for i in 0..300 {
        fs.put(&alloc::format!("top/f{i:03}"), FileKind::Directory, b"");
    }
    let mut files = session(fs);
    opened(&mut files, &folder(1, "top")).expect("opened");
    watch(
        &mut files,
        40,
        1,
        NAMES.with(NotifyFilter::LAST_WRITE),
        true,
    );
    let ids = followed(&files);
    assert_eq!(
        ids.len(),
        super::TREE_FOLDERS_MAX,
        "followed as far as the bound"
    );
    files
        .fs()
        .notice("top", "f299", Became::Changed, Some(true));
    files.folder_changed(ids[0]);
    assert_eq!(
        answered(&files.take_frames(), 40),
        Some(Err(NtStatus::NOTIFY_ENUM_DIR))
    );
}
