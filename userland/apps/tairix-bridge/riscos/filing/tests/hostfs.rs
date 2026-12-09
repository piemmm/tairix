//! HostFS through FileSwitch: a session whose roots are served in-process,
//! over the fixture tree, reached by the SWIs a program calls.

mod common;

use common::served::{session, session_with, Relay, NOW};
use common::{block, call, command, info, load, read, save, text, variable};

use std::cell::Cell;
use std::rc::Rc;

use tairix_abi::Errno;
use tairix_fscopy::fixture::Tree;
use tairix_fscopy::tree::Roots;
use tairix_fsmeta::preset::acorn;
use tairix_riscos_filing::hostfs::server::{Given, Server};
use tairix_riscos_filing::hostfs::{self, protocol::Request};
use tairix_riscos_kernel::os::Os;
use tairix_riscos_kernel::swi::os::{
    args, file, find, fs_control, ARGS, BPUT, FILE, FIND, FS_CONTROL, GBPB, READ_VAR_VAL,
};

/// `name` canonicalised.
fn canonical(os: &mut Os<'_>, name: &[u8]) -> Vec<u8> {
    let name = text(os, name);
    let buffer = os.rma_claim(256).expect("room");
    call(
        os,
        FS_CONTROL,
        &[fs_control::CANONICALISE, name, buffer, 0, 0, 256],
    )
    .expect("canonical");
    os.read_zstring(buffer, 256).expect("its name")
}

#[test]
fn the_users_own_disc_is_the_sessions_home() {
    let tree = Tree::new().dir("/home").dir("/apps");
    let mut session = session_with(
        &tree,
        Some(("/home", "RISC OS")),
        &[("/apps", "Apps", false)],
    );
    let mut os = session.kernel.os();
    assert_eq!(
        hostfs::home(&mut os).ok(),
        Some((b"HostFS::RISC\xA0OS.$".to_vec(), true))
    );
    assert_eq!(
        info(&mut os, b"HostFS::Choices.$").map_err(|(number, _)| number),
        Err(0x1_99D4),
        "a session with a disc of its own keeps no choices in memory"
    );
}

#[test]
fn a_session_with_no_disc_of_its_own_keeps_choices_on_a_memory_disc() {
    let tree = Tree::new().dir("/apps");
    let mut session = session(&tree, &[("/apps", "Apps", false)]);
    let mut os = session.kernel.os();
    assert_eq!(
        hostfs::home(&mut os).ok(),
        Some((b"HostFS::Choices.$".to_vec(), false))
    );
    save(&mut os, b"HostFS::Choices.$.App", 0xFFF, b"chosen").expect("written to memory");
    assert_eq!(
        load(&mut os, b"HostFS::Choices.$.App", 6).ok().as_deref(),
        Some(&b"chosen"[..])
    );
    assert_eq!(
        tree.names("/"),
        ["apps"],
        "nothing reached the session's roots"
    );
}

#[test]
fn each_root_and_scrap_and_transfer_are_discs_of_hostfs() {
    let tree = Tree::new().dir("/docs").dir("/apps");
    let mut session = session(
        &tree,
        &[("/docs", "RISC OS", true), ("/apps", "Apps", false)],
    );
    let mut os = session.kernel.os();
    assert_eq!(
        canonical(&mut os, b"HostFS:$.x"),
        b"HostFS::RISC\xA0OS.$.x",
        "the first root is the default"
    );
    assert_eq!(
        canonical(&mut os, b"HostFS::apps.$"),
        b"HostFS::Apps.$",
        "a disc named ignoring case"
    );
    for disc in [&b"Scrap"[..], b"Transfer"] {
        let mut name = b"HostFS::".to_vec();
        name.extend_from_slice(disc);
        name.extend_from_slice(b".$");
        assert_eq!(info(&mut os, &name).map(|info| info.0), Ok(2), "{disc:?}");
    }
    let variable = text(&mut os, b"Wimp$ScrapDir");
    let value = os.rma_claim(64).expect("room");
    let regs = call(&mut os, READ_VAR_VAL, &[variable, value, 64, 0, 0]).expect("set");
    assert_eq!(
        read(&mut os, value, regs.r[2] as usize),
        b"HostFS::Scrap.$",
        "Wimp$ScrapDir names Scrap"
    );
    let missing = info(&mut os, b"HostFS::Nowhere.$");
    assert!(missing.is_err(), "no such disc: {missing:?}");
}

/// The configured filing system is current from a session's start, as from
/// a machine's reset, so a name with no prefix is its own.
#[test]
fn the_configured_filing_system_is_current_from_the_start() {
    let tree = Tree::new().dir("/docs").file("/docs/Observed", b"seen");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    assert_eq!(info(&mut os, b"$.Observed").map(|info| info.0), Ok(1));
    assert_eq!(info(&mut os, b"Observed").map(|info| info.0), Ok(1));
}

/// A name's `<n>` codes and `<variable>` references, a macro's included, are
/// expanded before it is resolved, wherever they stand in it, and a quoted
/// name loses its quotes; `|` and a quote within a name stay themselves, an
/// unset variable is nothing, and an unclosed `<` is itself: as RISC OS 5's
/// FileSwitch takes each of these names.
#[test]
fn a_names_codes_and_variables_are_expanded_before_it_is_resolved() {
    let tree = Tree::new().dir("/docs").file("/docs/Observed", b"seen");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    for line in [
        &b"Set Probe$Dir HostFS:$"[..],
        b"Set Probe$Leaf Observed",
        b"SetMacro Probe$Macro <Probe$Dir>",
    ] {
        command(&mut os, line).expect("set");
    }
    for name in [
        &b"<Probe$Dir>.Observed"[..],
        b"<probe$dir>.<Probe$Leaf>",
        b"<Probe$Macro>.Observed",
        b"HostFS:$.<79>bserved",
        b"HostFS:<Probe$Leaf>",
        b"\"HostFS:$.Observed\"",
    ] {
        assert_eq!(
            info(&mut os, name).map(|info| info.0),
            Ok(1),
            "{}",
            String::from_utf8_lossy(name)
        );
    }
    assert_eq!(info(&mut os, b"<Probe$Dir>").map(|info| info.0), Ok(2));
    assert_eq!(
        info(&mut os, b"HostFS:$.|!Observed").map_err(|(number, _)| number),
        Err(0xCC),
        "`|!` is no escape: the name is refused, not taken as a Latin-1 one"
    );
    for name in [
        &b"HostFS:$.|Observed"[..],
        b"HostFS:$.\"Observed\"",
        b"HostFS:$.<34>Observed",
        b"<Unset$Nothing>.Observed",
        b"<Probe$Dir",
    ] {
        assert_eq!(
            info(&mut os, name).map_err(|(number, _)| number),
            Err(0xCC),
            "refused as RISC OS 5's FileSwitch refuses it: {}",
            String::from_utf8_lossy(name)
        );
    }
    assert_eq!(
        info(&mut os, b"HostFS#X:$.Observed").map_err(|(number, _)| number),
        Err(0x40F),
        "a special field HostFS takes none of"
    );
    for plain in [&b"HostFS#X"[..], b"HostFS#"] {
        assert_eq!(
            info(&mut os, plain).map(|info| info.0),
            Ok(0),
            "no colon, no prefix: a name of the current disc's: {}",
            String::from_utf8_lossy(plain)
        );
    }
}

/// A path that leads nowhere — a directory missing, a file gone through, a
/// wildcard that matched nothing, a leaf that crosses to `.` — is nothing to
/// read or delete and nowhere to make an object, as FileCore answers each, in
/// HostFS's own numbers; a name FileCore refuses to hold, HostFS refuses too.
#[test]
fn a_path_to_nowhere_is_answered_as_filecore_answers_it() {
    let tree = Tree::new().dir("/docs").file("/docs/AFile,ffd", b"data");
    let mut session = session(&tree, &[("/docs", "HostFS", true)]);
    let mut os = session.kernel.os();
    let read_type = |os: &mut Os<'_>, name: &[u8]| {
        let name = text(os, name);
        call(os, FILE, &[17, name])
            .map(|regs| regs.r[0])
            .map_err(|(number, _)| number)
    };
    for name in [
        &b"HostFS:$.NoDir.File"[..],
        b"HostFS:$.AFile.Inside",
        b"HostFS:$.#NoMatch",
        b"HostFS:$.NoDir.#X",
        b"HostFS:$.N*D.File",
        b"HostFS:$./",
    ] {
        assert_eq!(read_type(&mut os, name), Ok(0), "{}", lossy(name));
    }
    assert_eq!(read_type(&mut os, b"HostFS:$.X@Y"), Err(0x1_99CC));
    let missing = text(&mut os, b"HostFS:$.NoDir.File");
    assert_eq!(
        call(&mut os, FILE, &[6, missing]).map(|regs| regs.r[0]),
        Ok(0),
        "a deletion beneath nothing deletes nothing"
    );
    assert_eq!(
        save(&mut os, b"HostFS:$.NoDir.New", 0xFFD, b"x").map_err(|(n, _)| n),
        Err(0x1_99D6)
    );
    let under_a_file = text(&mut os, b"HostFS:$.AFile.New");
    assert_eq!(
        call(&mut os, FILE, &[8, under_a_file]).map_err(|(n, _)| n),
        Err(0x1_99D6)
    );
    for (to, number) in [
        (&b"HostFS:$.NoDir.Else"[..], 0x1_99D6),
        (b"HostFS:$.#Else", 0x1_99FD),
    ] {
        let from = text(&mut os, b"HostFS:$.AFile");
        let to = text(&mut os, to);
        assert_eq!(
            call(&mut os, FS_CONTROL, &[fs_control::RENAME, from, to]).map_err(|(n, _)| n),
            Err(number)
        );
    }
    for (mode, name, number) in [
        (0x8F, &b"HostFS:$.#New"[..], 0x1_99FD),
        (0x8F, b"HostFS:$.AFile.New", 0xD6),
        (0x4F, b"HostFS:$.#NoMatch", 0xD6),
    ] {
        let at = text(&mut os, name);
        assert_eq!(
            call(&mut os, FIND, &[mode, at]).map_err(|(n, _)| n),
            Err(number),
            "{mode:#X} {}",
            lossy(name)
        );
    }
    command(&mut os, b"Wipe HostFS:$.#NoMatch ~C~V").expect("nothing to wipe");
    assert_eq!(
        tree.names("/docs"),
        ["AFile,ffd"],
        "nothing made, nothing gone"
    );
}

fn lossy(name: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(name)
}

/// A folder handed over once the session runs is a disc a program finds by
/// its name, holding the folder, so what it runs is given its directory as
/// RISC OS names one, ending in the folder's own name; the session's roots
/// are asked for again when a name misses.
#[test]
fn a_disc_handed_over_once_the_session_runs_is_found_by_its_name() {
    let tree = Tree::new()
        .dir("/docs")
        .dir("/edit")
        .file("/edit/!Run,feb", b"Set Edit$Dir <Obey$Dir>\n");
    let mut session = session(&tree, &[("/docs", "RISC OS", true)]);
    let missing = info(&mut session.kernel.os(), b"HostFS::!Edit.$");
    assert!(missing.is_err(), "not yet handed over: {missing:?}");
    let edit = Given {
        dir: tree.open_dir("/edit", false).expect("a root"),
        name: String::from("!Edit"),
        writable: false,
    };
    let node = tairix_abi::FileId {
        volume: [2; 16],
        node: 9,
    };
    {
        let mut server = session.server.borrow_mut();
        let mut adding = server.adding();
        let placed = adding.add_root(edit, node).expect("room for it");
        assert_eq!(
            (&placed.disc[..], &placed.leaf[..]),
            (&b"!Edit"[..], &b"!Edit"[..])
        );
        adding.commit();
    }
    let mut os = session.kernel.os();
    assert_eq!(
        info(&mut os, b"HostFS::!Edit.$").map(|info| info.0),
        Ok(2),
        "its root, found once asked for again"
    );
    assert_eq!(
        info(&mut os, b"HostFS::!Edit.$.!Edit").map(|info| info.0),
        Ok(2),
        "the folder in it"
    );
    let (kind, load_word, _, _) = info(&mut os, b"HostFS::!Edit.$.!Edit.!Run").expect("its !Run");
    assert_eq!((kind, (load_word >> 8) & 0xFFF), (1, 0xFEB));
    command(&mut os, b"Run HostFS::!Edit.$.!Edit.!Run").expect("run");
    assert_eq!(
        variable(&mut os, b"Edit$Dir").as_deref(),
        Some(&b"HostFS::!Edit.$.!Edit"[..])
    );
    assert_eq!(
        canonical(&mut os, b"HostFS:$.x"),
        b"HostFS::RISC\xA0OS.$.x",
        "the first disc is still the default"
    );
}

#[test]
fn a_file_saved_through_hostfs_is_the_hosts_and_loads_back() {
    let tree = Tree::new()
        .dir("/docs")
        .file("/docs/Prog,ffb", b"\r\x00\x0a\x05\xf1\r\xff");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    save(&mut os, b"HostFS:$.Letter", 0xFFF, b"Dear all").expect("saved");
    assert_eq!(tree.bytes("/docs/Letter"), Some(b"Dear all".to_vec()));
    let (kind, load_word, _, length) = info(&mut os, b"HostFS:$.Letter").expect("its info");
    assert_eq!((kind, (load_word >> 8) & 0xFFF, length), (1, 0xFFF, 8));
    assert_eq!(
        load(&mut os, b"HostFS:$.letter", 8),
        Ok(b"Dear all".to_vec()),
        "found ignoring case"
    );
    let (_, prog, _, _) = info(&mut os, b"HostFS:$.Prog").expect("the program");
    assert_eq!((prog >> 8) & 0xFFF, 0xFFB, "typed by its suffix");
}

#[test]
fn a_stream_writes_extends_and_reads_back_a_host_file() {
    let tree = Tree::new().dir("/docs");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let name = text(&mut os, b"HostFS:$.Log");
    let handle = call(&mut os, FIND, &[0x80, name]).expect("opened").r[0];
    let data: Vec<u8> = (0..5000u32).map(|n| (n % 251) as u8).collect();
    let from = block(&mut os, &data);
    call(&mut os, GBPB, &[2, handle, from, 5000]).expect("written");
    call(&mut os, BPUT, &[u32::from(b'!'), handle]).expect("put");
    call(&mut os, ARGS, &[3, handle, 6000]).expect("extended");
    call(&mut os, FIND, &[0, handle]).expect("closed");
    let mut expected = data.clone();
    expected.push(b'!');
    expected.resize(6000, 0);
    assert_eq!(tree.bytes("/docs/Log"), Some(expected.clone()));
    let handle = call(&mut os, FIND, &[0x40, name]).expect("opened").r[0];
    assert_eq!(
        call(&mut os, ARGS, &[2, handle]).expect("its extent").r[2],
        6000
    );
    let to = os.rma_claim(6000).expect("room");
    call(&mut os, GBPB, &[4, handle, to, 6000]).expect("read");
    call(&mut os, FIND, &[0, handle]).expect("closed");
    assert_eq!(read(&mut os, to, 6000), expected);
}

/// `name` made and opened to be written, a byte written to it: its handle.
fn written(os: &mut Os<'_>, name: &[u8]) -> u32 {
    let name = text(os, name);
    let handle = call(os, FIND, &[find::OUTPUT, name]).expect("opened").r[0];
    call(os, BPUT, &[u32::from(b'A'), handle]).expect("written");
    handle
}

/// The file on `handle` closed.
fn close(os: &mut Os<'_>, handle: u32) {
    call(os, FIND, &[find::CLOSE, handle]).expect("closed");
}

fn delete(os: &mut Os<'_>, name: &[u8]) {
    let name = text(os, name);
    call(os, FILE, &[file::DELETE, name]).expect("deleted");
}

fn rename(os: &mut Os<'_>, from: &[u8], to: &[u8]) {
    let (from, to) = (text(os, from), text(os, to));
    call(os, FS_CONTROL, &[fs_control::RENAME, from, to]).expect("renamed");
}

/// `name` given the load and execution words `load` and `exec`, readable and
/// writable.
fn stamp(os: &mut Os<'_>, name: &[u8], load: u32, exec: u32) {
    let name = text(os, name);
    call(os, FILE, &[file::WRITE_INFO, name, load, exec, 0, 3]).expect("stamped");
}

/// What `name` is, and its length.
fn kind_and_length(os: &mut Os<'_>, name: &[u8]) -> (u32, u32) {
    let (kind, _, _, length) = info(os, name).expect("its information");
    (kind, length)
}

/// Recorded on RISC OS 5.30's HostFS: a file open on it may be deleted,
/// renamed or saved over and still closes, each change standing.
#[test]
fn a_file_open_on_hostfs_may_be_deleted_renamed_or_saved_over_and_still_closes() {
    let tree = Tree::new().dir("/docs");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let gone = written(&mut os, b"HostFS:$.Gone");
    delete(&mut os, b"HostFS:$.Gone");
    call(&mut os, BPUT, &[u32::from(b'B'), gone]).expect("written after");
    close(&mut os, gone);
    assert_eq!(kind_and_length(&mut os, b"HostFS:$.Gone").0, 0);
    let moved = written(&mut os, b"HostFS:$.Before");
    rename(&mut os, b"HostFS:$.Before", b"HostFS:$.After");
    close(&mut os, moved);
    assert_eq!(kind_and_length(&mut os, b"HostFS:$.Before").0, 0);
    assert_eq!(
        kind_and_length(&mut os, b"HostFS:$.After"),
        (1, 1),
        "its byte written where it lies"
    );
    let over = written(&mut os, b"HostFS:$.Over");
    save(&mut os, b"HostFS:$.Over", 0xFFD, b"seven!!").expect("saved over");
    close(&mut os, over);
    assert_eq!(
        kind_and_length(&mut os, b"HostFS:$.Over"),
        (1, 1),
        "the file the handle is on, its extent set as it closes"
    );
    save(&mut os, b"HostFS:$.Read", 0xFFD, b"abc").expect("saved");
    let name = text(&mut os, b"HostFS:$.Read");
    let read = call(&mut os, FIND, &[find::INPUT, name]).expect("opened").r[0];
    delete(&mut os, b"HostFS:$.Read");
    close(&mut os, read);
    assert_eq!(kind_and_length(&mut os, b"HostFS:$.Read").0, 0);
}

/// Recorded on RISC OS 5.30's HostFS: a closing file's stamp goes to the
/// file itself. Renamed while open, it is restamped where it lies, its type
/// kept; deleted, another made under its name keeps its own.
#[test]
fn a_closing_files_stamp_goes_to_the_file_itself_wherever_its_name_has_gone() {
    let tree = Tree::new().dir("/docs");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    save(&mut os, b"HostFS:$.Typed", 0x123, b"abc").expect("saved");
    stamp(&mut os, b"HostFS:$.Typed", 0xFFF1_2300, 0);
    let name = text(&mut os, b"HostFS:$.Typed");
    let typed = call(&mut os, FIND, &[find::UPDATE, name])
        .expect("opened")
        .r[0];
    call(&mut os, BPUT, &[u32::from(b'A'), typed]).expect("written");
    rename(&mut os, b"HostFS:$.Typed", b"HostFS:$.Moved");
    close(&mut os, typed);
    let (_, load, exec, _) = info(&mut os, b"HostFS:$.Moved").expect("its information");
    let now = acorn::encode_typed(acorn::Filetype::from_low_bits(0x123), NOW).expect("a stamp");
    assert_eq!((load, exec), now);
    let replaced = written(&mut os, b"HostFS:$.Replaced");
    delete(&mut os, b"HostFS:$.Replaced");
    save(&mut os, b"HostFS:$.Replaced", 0x456, b"new").expect("made again");
    stamp(&mut os, b"HostFS:$.Replaced", 0xFFF4_5600, 0);
    let made = info(&mut os, b"HostFS:$.Replaced");
    close(&mut os, replaced);
    assert_eq!(info(&mut os, b"HostFS:$.Replaced"), made);
}

/// A close HostFS's server refuses leaves the file open, FileSwitch's handle
/// still naming it, so a close asked again can finish.
#[test]
fn a_refused_close_leaves_the_file_open_to_be_closed_again() {
    let tree = Tree::new()
        .dir("/docs")
        .refuse("attr_set /docs/Full", Errno::NoSpace);
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let handle = written(&mut os, b"HostFS:$.Made");
    tree.rename("/docs/Made", "/docs/Full");
    assert!(
        call(&mut os, FIND, &[find::CLOSE, handle]).is_err(),
        "the volume refused its stamp"
    );
    let status = call(&mut os, ARGS, &[args::STATUS, handle]).expect("its status");
    assert_eq!(status.r[0] & args::status::UNALLOCATED, 0, "still open");
    tree.rename("/docs/Full", "/docs/Kept");
    close(&mut os, handle);
    assert_eq!(tree.bytes("/docs/Kept"), Some(b"A".to_vec()));
}

#[test]
fn a_directory_is_listed_and_its_objects_renamed_copied_and_wiped() {
    let tree = Tree::new()
        .file("/docs/Alpha", b"a")
        .file("/docs/Read Me.txt", b"r")
        .file("/docs/Dir/Inside", b"i");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let dir = text(&mut os, b"HostFS:$");
    let buffer = os.rma_claim(512).expect("room");
    let regs = call(&mut os, GBPB, &[9, dir, buffer, 8, 0, 512, 0]).expect("listed");
    assert_eq!(regs.r[3], 3);
    let names: Vec<Vec<u8>> = read(&mut os, buffer, 512)
        .split(|&byte| byte == 0)
        .take(3)
        .map(<[u8]>::to_vec)
        .collect();
    assert_eq!(
        names,
        [&b"Alpha"[..], b"Dir", b"Read\xA0Me/txt"],
        "a space a hard space"
    );
    let (from, to) = (
        text(&mut os, b"HostFS:$.Alpha"),
        text(&mut os, b"HostFS:$.Beta"),
    );
    call(&mut os, FS_CONTROL, &[fs_control::RENAME, from, to]).expect("renamed");
    assert!(tree.exists("/docs/Beta") && !tree.exists("/docs/Alpha"));
    let copy = text(&mut os, b"HostFS:$.Gamma");
    call(&mut os, FS_CONTROL, &[fs_control::COPY, to, copy, 0]).expect("copied");
    assert_eq!(tree.bytes("/docs/Gamma"), Some(b"a".to_vec()));
    let wiped = text(&mut os, b"HostFS:$.Dir");
    call(&mut os, FS_CONTROL, &[fs_control::WIPE, wiped, 0, 1]).expect("wiped");
    assert!(!tree.exists("/docs/Dir"));
}

/// Recorded on RISC OS 5.30's HostFS for a directory of three: read one at
/// a time, each count and next offset; read ten at once, the same.
#[test]
fn a_listing_ends_only_with_a_read_that_finds_none_left() {
    let tree = Tree::new()
        .file("/d/F1", b"a")
        .file("/d/F2", b"b")
        .file("/d/F3", b"c");
    let mut session = session(&tree, &[("/d", "D", true)]);
    let mut os = session.kernel.os();
    let dir = text(&mut os, b"HostFS:$");
    let buffer = os.rma_claim(512).expect("room");
    let mut steps = Vec::new();
    let mut offset = 0;
    while steps.len() < 6 {
        let regs = call(&mut os, GBPB, &[10, dir, buffer, 1, offset, 512, 0]).expect("read");
        steps.push((regs.r[3], regs.r[4]));
        offset = regs.r[4];
        if offset == u32::MAX {
            break;
        }
    }
    assert_eq!(steps, [(1, 1), (1, 2), (1, 3), (0, u32::MAX)]);
    let regs = call(&mut os, GBPB, &[10, dir, buffer, 10, 0, 512, 0]).expect("read");
    assert_eq!(
        (regs.r[3], regs.r[4]),
        (3, 3),
        "the next offset, not the end"
    );
}

#[test]
fn hostfs_numbers_its_own_errors_beside_its_filing_system() {
    let tree = Tree::new().dir("/docs");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    assert_eq!(
        info(&mut os, b"HostFS::Nowhere.$").map_err(|(number, _)| number),
        Err(0x1_99D4),
        "disc not found, as RPCEmu's HostFS numbers it under RISC OS 5"
    );
    assert_eq!(
        info(&mut os, b"HostFS:$.Missing").map(|(kind, ..)| kind),
        Ok(0),
        "nothing there is FileSwitch's answer, not an error of HostFS's"
    );
}

#[test]
fn a_root_the_session_may_not_write_refuses_every_change() {
    let tree = Tree::new().file("/apps/App", b"x");
    let mut session = session(&tree, &[("/apps", "Apps", false)]);
    let mut os = session.kernel.os();
    assert!(save(&mut os, b"HostFS:$.New", 0xFFF, b"n").is_err());
    let name = text(&mut os, b"HostFS:$.App");
    assert!(
        call(&mut os, FIND, &[0xC0, name]).is_err(),
        "opened for update"
    );
    assert!(call(&mut os, FILE, &[6, name]).is_err(), "deleted");
    assert_eq!(tree.names("/apps"), ["App"]);
    assert_eq!(
        load(&mut os, b"HostFS:$.App", 1),
        Ok(b"x".to_vec()),
        "still read"
    );
}

#[test]
fn scrap_is_held_in_the_sessions_own_memory() {
    let tree = Tree::new().dir("/docs");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let data: Vec<u8> = (0..10_000u32).map(|n| (n % 241) as u8).collect();
    save(&mut os, b"HostFS::Scrap.$.Handed", 0xFFD, &data).expect("saved");
    assert_eq!(
        load(&mut os, b"HostFS::Scrap.$.Handed", data.len()),
        Ok(data)
    );
    assert_eq!(session.reads.get(), 0, "nothing crossed the relay");
    assert!(tree.names("/docs").is_empty(), "nor reached the host");
    let name = text(&mut os, b"HostFS::Scrap.$.Handed");
    call(&mut os, FILE, &[6, name]).expect("deleted");
    assert_eq!(
        info(&mut os, b"HostFS::Scrap.$.Handed").map(|info| info.0),
        Ok(0)
    );
}

#[test]
fn a_file_read_again_comes_from_the_read_cache_until_it_changes() {
    let tree = Tree::new().file("/docs/Big", b"");
    let first: Vec<u8> = (0..10_000u32).map(|n| (n % 239) as u8).collect();
    tree.write("/docs/Big", &first);
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    assert_eq!(
        load(&mut os, b"HostFS:$.Big", first.len()),
        Ok(first.clone())
    );
    let fetched = session.reads.get();
    assert_eq!(fetched, 3, "a block at a time");
    assert_eq!(load(&mut os, b"HostFS:$.Big", first.len()), Ok(first));
    assert_eq!(session.reads.get(), fetched, "the version read already");
    let second = vec![7; 10_000];
    tree.write("/docs/Big", &second);
    assert_eq!(
        load(&mut os, b"HostFS:$.Big", second.len()),
        Ok(second),
        "never a version gone"
    );
    assert_eq!(session.reads.get(), fetched + 3);
}

#[test]
fn a_delivered_file_is_read_from_transfer() {
    let tree = Tree::new().file("/drop/Note.txt", b"from the desktop");
    let mut session = session(&tree, &[("/drop", "Docs", true)]);
    let file = tree
        .open_file("/drop/Note.txt", false, false)
        .expect("the dropped file");
    let mut path = Vec::new();
    {
        let mut server = session.server.borrow_mut();
        let mut adding = server.adding();
        adding
            .deliver("Note.txt", file, false, &mut path)
            .expect("delivered");
        adding.commit();
    }
    assert_eq!(path, b"HostFS::Transfer.$.1.Note/txt");
    let mut os = session.kernel.os();
    let (kind, load_word, _, length) = info(&mut os, &path).expect("its info");
    assert_eq!((kind, (load_word >> 8) & 0xFFF, length), (1, 0xFFF, 16));
    assert_eq!(load(&mut os, &path, 16), Ok(b"from the desktop".to_vec()));
    assert!(
        save(&mut os, &path, 0xFFF, b"over").is_err(),
        "not delivered writable"
    );
    assert_eq!(
        tree.bytes("/drop/Note.txt"),
        Some(b"from the desktop".to_vec())
    );
}

#[test]
fn a_relay_that_answers_wrongly_fails_the_call_and_the_session_goes_on() {
    let tree = Tree::new().file("/docs/File", b"f");
    let given = vec![Given {
        dir: tree.open_dir("/docs", false).expect("a root"),
        name: "Docs".to_string(),
        writable: true,
    }];
    let mut server = Server::new(None, given, [1; 16], 1);
    let mut kernel = common::kernel_on(Box::new(Relay {
        answer: move |request: &[u8], reply: &mut Vec<u8>| match Request::decode(request) {
            Some(Request::Roots) => {
                server.serve(request, reply);
                true
            }
            Some(Request::Read { .. }) => {
                reply.extend_from_slice(&[1, 9]);
                true
            }
            _ => false,
        },
    }));
    let mut os = kernel.os();
    assert!(
        info(&mut os, b"HostFS:$.File").is_err(),
        "a malformed reply"
    );
    assert!(load(&mut os, b"HostFS:$.File", 1).is_err(), "no reply");
    assert_eq!(
        info(&mut os, b"Resources:$.Resources").map(|info| info.0),
        Ok(2),
        "the session goes on"
    );
}

#[test]
fn a_session_with_no_relay_has_scrap_alone() {
    let mut kernel = common::kernel();
    let mut os = kernel.os();
    assert_eq!(canonical(&mut os, b"HostFS:$"), b"HostFS::Scrap.$");
}

#[test]
fn a_file_too_large_to_buffer_is_refused_and_let_go() {
    let tree = Tree::new().file("/docs/Huge", b"h");
    let given = vec![Given {
        dir: tree.open_dir("/docs", false).expect("a root"),
        name: "Docs".to_string(),
        writable: true,
    }];
    let mut server = Server::new(None, given, [1; 16], 1);
    let (opens, closes) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (opens_seen, closes_seen) = (Rc::clone(&opens), Rc::clone(&closes));
    let mut kernel = common::kernel_on(Box::new(Relay {
        answer: move |request: &[u8], reply: &mut Vec<u8>| {
            server.serve(request, reply);
            match Request::decode(request) {
                Some(Request::Open { .. }) => {
                    opens_seen.set(opens_seen.get() + 1);
                    // The extent, after the reply's tag and handle.
                    reply[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
                }
                Some(Request::Close { .. }) => closes_seen.set(closes_seen.get() + 1),
                _ => {}
            }
            true
        },
    }));
    let mut os = kernel.os();
    let name = text(&mut os, b"HostFS:$.Huge");
    assert!(
        call(&mut os, FIND, &[0x40, name]).is_err(),
        "too large to buffer"
    );
    assert_eq!(
        (opens.get(), closes.get()),
        (1, 1),
        "the server's handle let go"
    );
}

#[test]
fn an_ensure_past_the_largest_file_answers_without_overflowing() {
    let tree = Tree::new().file("/docs/Small", b"s");
    let mut session = session(&tree, &[("/docs", "Docs", true)]);
    let mut os = session.kernel.os();
    let name = text(&mut os, b"HostFS:$.Small");
    let handle = call(&mut os, FIND, &[0xC0, name]).expect("opened").r[0];
    let ensured = call(&mut os, ARGS, &[6, handle, u32::MAX - 1]).expect("ensured");
    assert!(
        ensured.r[2] >= u32::MAX - 1,
        "at least what was asked: {:#x}",
        ensured.r[2]
    );
    call(&mut os, FIND, &[0, handle]).expect("closed");
}
