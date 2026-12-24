//! HostFS's server over the in-memory tree: names, case, metadata, listings,
//! open files and changes, as RISC OS sees each.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::time::Time64;
use tairix_abi::Errno;
use tairix_fscopy::fixture::{Handle, Tree};
use tairix_fscopy::tree::Roots;
use tairix_fsmeta::preset::acorn;
use tairix_fsmeta::preset::acorn::fileswitch::{OWNER_READ, OWNER_WRITE, PUBLIC_WRITE};

use super::{Given, Placed, Server, Unrooted};
use crate::hostfs::protocol::{Kind, Object, Refusal, Reply, Request, Version, ROOTS_MOST};

pub(super) const SEED: [u8; 16] = [3; 16];

pub(super) fn given(tree: &Tree, path: &str, name: &str, writable: bool) -> Given<Handle> {
    Given {
        dir: tree.open_dir(path, false).expect("a root"),
        name: String::from(name),
        writable,
    }
}

fn placed(disc: &[u8], leaf: &[u8]) -> Placed {
    Placed {
        disc: disc.to_vec(),
        leaf: leaf.to_vec(),
    }
}

fn server(tree: &Tree, writable: bool) -> Server<Handle> {
    Server::new(None, vec![given(tree, "/", "Disc", writable)], SEED, 0x12)
}

/// The server's encoded answer to `request`.
fn answer(server: &mut Server<Handle>, request: &Request<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    request.encode(&mut bytes);
    let mut out = Vec::new();
    server.serve(&bytes, &mut out);
    out
}

/// The server's reply to `request`, which carries no bytes of a file.
pub(super) fn ask(server: &mut Server<Handle>, request: &Request<'_>) -> Reply<'static> {
    let out = answer(server, request);
    match Reply::decode(&out, request).expect("a reply that answers the request") {
        Reply::Roots { seed, own, discs } => Reply::Roots { seed, own, discs },
        Reply::Object(object) => Reply::Object(object),
        Reply::Entries { next, entries } => Reply::Entries { next, entries },
        Reply::Opened {
            handle,
            extent,
            writable,
            version,
        } => Reply::Opened {
            handle,
            extent,
            writable,
            version,
        },
        Reply::Wrote(count) => Reply::Wrote(count),
        Reply::Done => Reply::Done,
        Reply::Space { free, total } => Reply::Space { free, total },
        Reply::Refused(refusal) => Reply::Refused(refusal),
        Reply::Bytes(_) => panic!("bytes are read through `bytes`"),
    }
}

/// `length` bytes of the file on `handle` from `offset`, or the refusal.
pub(super) fn bytes(
    server: &mut Server<Handle>,
    handle: u32,
    offset: u32,
    length: u32,
) -> Result<Vec<u8>, Refusal> {
    let request = Request::ReadBytes {
        handle,
        offset,
        length,
    };
    let out = answer(server, &request);
    match Reply::decode(&out, &request).expect("a reply that answers the request") {
        Reply::Bytes(bytes) => Ok(bytes.to_vec()),
        Reply::Refused(refusal) => Err(refusal),
        other => panic!("not what a read answers: {other:?}"),
    }
}

fn read(server: &mut Server<Handle>, path: &[u8]) -> Reply<'static> {
    ask(server, &Request::Read { root: 0, path })
}

fn object(server: &mut Server<Handle>, path: &[u8]) -> Object {
    match read(server, path) {
        Reply::Object(object) => object,
        other => panic!("an object for {path:?}: {other:?}"),
    }
}

fn names(server: &mut Server<Handle>, path: &[u8]) -> Vec<Vec<u8>> {
    match ask(
        server,
        &Request::List {
            root: 0,
            path,
            offset: 0,
            count: 64,
        },
    ) {
        Reply::Entries { entries, .. } => entries.into_iter().map(|(name, _)| name).collect(),
        other => panic!("a listing: {other:?}"),
    }
}

/// The type a typed load word gives.
pub(super) fn filetype(object: &Object) -> u32 {
    tairix_riscos_kernel::filing::fs::stamp::type_of(object.load)
        .unwrap_or_else(|| panic!("typed: {object:?}"))
}

#[test]
fn the_sessions_own_disc_comes_first_and_is_named_as_its_reply_says() {
    let tree = Tree::new().dir("/home").dir("/apps");
    let mut server = Server::new(
        Some(given(&tree, "/home", "RISC OS", true)),
        vec![given(&tree, "/apps", "Apps", false)],
        SEED,
        1,
    );
    let Reply::Roots { own, discs, .. } = ask(&mut server, &Request::Roots) else {
        panic!("the roots");
    };
    assert!(own, "the first disc is the session's own");
    assert_eq!(discs, [&b"RISC\xA0OS"[..], b"Apps", b"Transfer"]);
}

#[test]
fn each_root_is_a_disc_named_for_its_folder_and_made_unique() {
    let tree = Tree::new().dir("/a").dir("/b").dir("/c");
    let mut server = Server::new(
        None,
        vec![
            given(&tree, "/a", "RISC OS", true),
            given(&tree, "/b", "risc os", false),
            given(&tree, "/c", "My:Apps", false),
        ],
        SEED,
        1,
    );
    let Reply::Roots { seed, own, discs } = ask(&mut server, &Request::Roots) else {
        panic!("the roots");
    };
    assert_eq!(seed, SEED);
    assert!(!own, "no root was given as the session's own");
    assert_eq!(
        discs,
        [&b"RISC\xA0OS"[..], b"risc\xA0os2", b"My_Apps", b"Transfer"],
        "a space is a hard space, a clash ignoring case is numbered, a reserved character is `_`, Transfer last"
    );
    let named_transfer = Server::new(None, vec![given(&tree, "/a", "transfer", true)], SEED, 1);
    let mut named_transfer = named_transfer;
    let Reply::Roots { discs, .. } = ask(&mut named_transfer, &Request::Roots) else {
        panic!("the roots");
    };
    assert_eq!(
        discs,
        [&b"transfer"[..], b"Transfer2"],
        "Transfer's own name is made unique too"
    );
}

/// A root added once the session runs takes the number after every root
/// already held, Transfer's included, so no number a request names moves; the
/// same folder handed over again is the disc it was, and no root takes a name
/// the worker's own memory discs hold.
#[test]
fn a_root_added_later_takes_the_next_number_and_a_folder_handed_again_its_disc() {
    let tree = Tree::new()
        .dir("/home")
        .dir("/edit")
        .file("/edit/!Run", b"Run")
        .dir("/scrap");
    let mut server = Server::new(
        Some(given(&tree, "/home", "RISC OS", true)),
        vec![],
        SEED,
        1,
    );
    let mut adding = server.adding();
    assert_eq!(
        adding.add_root(given(&tree, "/edit", "!Edit", false), node(7)),
        Ok(placed(b"!Edit", b"!Edit"))
    );
    assert_eq!(
        adding.add_root(given(&tree, "/edit", "!Edit", false), node(7)),
        Ok(placed(b"!Edit", b"!Edit")),
        "handed over again"
    );
    assert_eq!(
        adding.add_root(given(&tree, "/scrap", "Scrap", true), node(8)),
        Ok(placed(b"Scrap2", b"Scrap")),
        "the worker's Scrap keeps its name"
    );
    adding.commit();
    let Reply::Roots { discs, .. } = ask(&mut server, &Request::Roots) else {
        panic!("the roots");
    };
    assert_eq!(
        discs,
        [&b"RISC\xA0OS"[..], b"Transfer", b"!Edit", b"Scrap2"],
        "Transfer keeps the number it started with"
    );
    let Reply::Object(object) = ask(
        &mut server,
        &Request::Read {
            root: 2,
            path: b"!Edit.!Run",
        },
    ) else {
        panic!("the added root reads by its number");
    };
    assert_eq!(object.kind, Kind::File);
}

fn node(number: u64) -> tairix_abi::FileId {
    tairix_abi::FileId {
        volume: [1; 16],
        node: number,
    }
}

/// A launch that fails part way leaves nothing it added: a folder it held
/// would otherwise be one its next launch finds already handed over, and
/// never boots.
#[test]
fn what_an_uncommitted_launch_added_is_let_go() {
    let tree = Tree::new().dir("/edit").file("/Doc", b"d");
    let mut server = Server::new(None, vec![], SEED, 1);
    {
        let mut adding = server.adding();
        assert_eq!(
            adding.add_root(given(&tree, "/edit", "!Edit", false), node(7)),
            Ok(placed(b"!Edit", b"!Edit"))
        );
        let mut whole = b"Run ".to_vec();
        let doc = tree.open_file("/Doc", false, false).expect("a file");
        adding
            .deliver("Doc", doc, false, &mut whole)
            .expect("delivered");
        assert_eq!(whole, b"Run HostFS::Transfer.$.1.Doc");
        let mut refused = b"Run ".to_vec();
        let wild = tree.open_file("/Doc", false, false).expect("a file");
        assert_eq!(
            adding.deliver("wild*card", wild, false, &mut refused),
            Err(Refusal::BadName)
        );
        assert_eq!(refused, b"Run ", "a refused delivery appends nothing");
    }
    let Reply::Roots { discs, .. } = ask(&mut server, &Request::Roots) else {
        panic!("the roots");
    };
    assert_eq!(discs, [&b"Transfer"[..]], "the folder let go");
    let Reply::Entries { entries, .. } = ask(
        &mut server,
        &Request::List {
            root: 0,
            path: b"",
            offset: 0,
            count: 8,
        },
    ) else {
        panic!("Transfer's listing");
    };
    assert!(entries.is_empty(), "the delivery let go");
    let mut adding = server.adding();
    assert_eq!(
        adding.add_root(given(&tree, "/edit", "!Edit", false), node(7)),
        Ok(placed(b"!Edit", b"!Edit")),
        "handed over afresh"
    );
    adding.commit();
    let Reply::Roots { discs, .. } = ask(&mut server, &Request::Roots) else {
        panic!("the roots");
    };
    assert_eq!(discs, [&b"Transfer"[..], b"!Edit"], "a disc of its own");
}

/// A folder handed over again is held with the access its new grant gives:
/// written once a write grant comes, a write grant a launch let go given
/// back, and written no more once a read-only grant comes.
#[test]
fn a_folder_handed_over_again_takes_its_new_grant_s_access() {
    let tree = Tree::new().dir("/edit");
    let mut server = Server::new(None, vec![], SEED, 1);
    let hand = |server: &mut Server<Handle>, writable: bool, commit: bool| {
        let mut adding = server.adding();
        assert_eq!(
            adding.add_root(given(&tree, "/edit", "!Edit", writable), node(7)),
            Ok(placed(b"!Edit", b"!Edit"))
        );
        if commit {
            adding.commit();
        }
    };
    let make = |server: &mut Server<Handle>, path: &[u8]| {
        ask(
            server,
            &Request::CreateDir {
                root: 1,
                path,
                load: 0,
                exec: 0,
            },
        )
    };
    let protected = Reply::Refused(Refusal::WriteProtected);
    hand(&mut server, false, true);
    assert_eq!(
        make(&mut server, b"!Edit.One"),
        protected,
        "first handed over read-only"
    );
    hand(&mut server, true, false);
    assert_eq!(
        make(&mut server, b"!Edit.Two"),
        protected,
        "a launch let go"
    );
    hand(&mut server, true, true);
    assert_ne!(
        make(&mut server, b"!Edit.Three"),
        protected,
        "handed over writable"
    );
    hand(&mut server, false, false);
    assert_eq!(
        make(&mut server, b"!Edit.Four"),
        protected,
        "handed over read-only"
    );
    assert_eq!(tree.names("/edit"), ["Three"]);
}

/// A server holding the folder `/edit` of `tree` handed over writable as
/// `!Edit`, alone in its disc.
fn holding_edit(tree: &Tree) -> Server<Handle> {
    let mut server = Server::new(None, vec![], SEED, 1);
    let mut adding = server.adding();
    assert_eq!(
        adding.add_root(given(tree, "/edit", "!Edit", true), node(7)),
        Ok(placed(b"!Edit", b"!Edit"))
    );
    adding.commit();
    server
}

fn edit_tree() -> Tree {
    Tree::new()
        .dir("/edit")
        .file("/edit/!Run,feb", b"Run")
        .dir("/edit/Sub")
}

/// A folder handed over is held in its disc's root, which holds it alone, so
/// its whole name ends in its own as RISC OS would have it: the root reads as
/// a directory nothing may be written to, listing the folder and nothing else.
#[test]
fn a_handed_folder_s_disc_reads_as_holding_it_alone() {
    let tree = edit_tree();
    let mut server = holding_edit(&tree);
    let read = |server: &mut Server<Handle>, path: &[u8]| {
        let Reply::Object(object) = ask(server, &Request::Read { root: 1, path }) else {
            panic!("an object");
        };
        object
    };
    let root = read(&mut server, b"");
    assert_eq!(root.kind, Kind::Directory);
    assert_eq!(
        root.attributes & (OWNER_WRITE | PUBLIC_WRITE),
        0,
        "never written"
    );
    assert_eq!(
        read(&mut server, b"!edit").kind,
        Kind::Directory,
        "any case"
    );
    assert_eq!(read(&mut server, b"!Edit.!Run").kind, Kind::File);
    assert_eq!(read(&mut server, b"Other"), Object::NOTHING);
    assert_eq!(read(&mut server, b"!Ed*"), Object::NOTHING, "no wildcard");
    let list = |server: &mut Server<Handle>, path| {
        ask(
            server,
            &Request::List {
                root: 1,
                path,
                offset: 0,
                count: 8,
            },
        )
    };
    let Reply::Entries { next, entries } = list(&mut server, b"") else {
        panic!("the disc's root listed");
    };
    assert_eq!(next, 1, "its one entry, the listing going on past it");
    assert_eq!(
        entries
            .iter()
            .map(|(name, _)| name.as_slice())
            .collect::<Vec<_>>(),
        [&b"!Edit"[..]]
    );
    assert_eq!(
        list(&mut server, b"Other"),
        Reply::Refused(Refusal::NotFound)
    );
}

/// Nothing is or may be put beside a handed folder, however writable it is,
/// and the folder itself is never made, deleted or renamed; within it, its
/// grant decides.
#[test]
fn nothing_is_put_beside_a_handed_folder_and_it_stays_as_handed() {
    let tree = edit_tree();
    let mut server = holding_edit(&tree);
    let mut refused = |request: &Request<'_>| match ask(&mut server, request) {
        Reply::Refused(refusal) => refusal,
        other => panic!("{other:?} where a refusal was due"),
    };
    let create = |path| Request::Create {
        root: 1,
        path,
        load: 0,
        exec: 0,
        length: 0,
    };
    assert_eq!(refused(&create(b"New")), Refusal::WriteProtected);
    assert_eq!(refused(&create(b"No.New")), Refusal::NotFound);
    assert_eq!(refused(&create(b"!Edit")), Refusal::IsADirectory);
    assert_eq!(
        refused(&Request::CreateDir {
            root: 1,
            path: b"",
            load: 0,
            exec: 0,
        }),
        Refusal::Exists
    );
    assert_eq!(
        refused(&Request::Delete {
            root: 1,
            path: b"!Edit",
        }),
        Refusal::AccessViolation,
        "the folder is never deleted"
    );
    let rename = |from, to| Request::Rename { root: 1, from, to };
    assert_eq!(
        refused(&rename(b"!Edit.Sub", b"Sub")),
        Refusal::WriteProtected,
        "never moved out beside it"
    );
    assert_eq!(
        refused(&rename(b"!Edit", b"!Other")),
        Refusal::AccessViolation,
        "the folder is never renamed"
    );
    assert_eq!(ask(&mut server, &create(b"!Edit.New")), Reply::Done);
    assert_eq!(tree.names("/edit"), ["!Run,feb", "New", "Sub"]);
}

/// A session holds as many discs as its roots reply may name, `Transfer`
/// among them, and refuses one more as full.
#[test]
fn a_root_past_the_most_a_session_holds_is_refused_as_full() {
    let tree = Tree::new().dir("/f");
    let mut server = Server::new(None, vec![], SEED, 1);
    let mut adding = server.adding();
    let most = u64::try_from(ROOTS_MOST).expect("few");
    for number in 1..most {
        let added = adding.add_root(given(&tree, "/f", "!F", false), node(number));
        assert!(added.is_ok(), "{number}: {added:?}");
    }
    assert_eq!(
        adding.add_root(given(&tree, "/f", "!F", false), node(most)),
        Err(Unrooted::Full)
    );
}

#[test]
fn a_files_type_comes_from_its_attributes_then_its_suffix_then_its_name() {
    let tree = Tree::new()
        .file("/kept", b"k")
        .attr(
            "/kept",
            "acorn.loadaddr",
            &acorn::addr_to_value(0xFFFF_F912),
        )
        .attr(
            "/kept",
            "acorn.execaddr",
            &acorn::addr_to_value(0x3456_789A),
        )
        .file("/Sprites,ff9", b"s")
        .file("/notes.txt", b"hello")
        .file("/mystery", b"?")
        .dir("/Sub");
    let mut server = server(&tree, true);
    let kept = object(&mut server, b"kept");
    assert_eq!(
        (kept.load, kept.exec),
        (0xFFFF_F912, 0x3456_789A),
        "the volume's own words"
    );
    assert_eq!(
        filetype(&object(&mut server, b"Sprites")),
        0xFF9,
        "the suffix, taken off the name"
    );
    let text = object(&mut server, b"notes/txt");
    assert_eq!(
        (filetype(&text), text.length, text.kind),
        (0xFFF, 5, Kind::File)
    );
    assert_eq!(filetype(&object(&mut server, b"mystery")), 0xFFD, "Data");
    assert_eq!(object(&mut server, b"Sub").kind, Kind::Directory);
    assert_eq!(object(&mut server, b"Gone"), Object::NOTHING);
    assert_eq!(object(&mut server, b"").kind, Kind::Directory, "the root");
    assert_eq!(
        text.attributes, 0x13,
        "the owner's read and write and the public's read"
    );
}

/// A read of an object's metadata the host refuses refuses the request: a
/// type guessed in its place is the one a later write would keep.
#[test]
fn a_refused_metadata_read_refuses_rather_than_guess_a_type() {
    let tree = Tree::new()
        .file("/!Run", b"r")
        .attr(
            "/!Run",
            "acorn.loadaddr",
            &acorn::addr_to_value(0xFFFF_F842),
        )
        .attr(
            "/!Run",
            "acorn.execaddr",
            &acorn::addr_to_value(0x32E5_427C),
        )
        .refuse("attr_value /!Run", Errno::PermissionDenied);
    let mut server = server(&tree, true);
    assert_eq!(
        read(&mut server, b"!Run"),
        Reply::Refused(Refusal::AccessViolation)
    );
    assert!(
        names(&mut server, b"").is_empty(),
        "nor is it listed as some other type"
    );
}

/// A volume keeping a file's decoded type, beside its words or instead of
/// them, types it so: HostFS serves the type the desktop reads.
#[test]
fn a_files_kept_type_stands_beside_or_instead_of_its_words() {
    let typed = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFF8), 0x12_3456_789A)
        .expect("a stamp");
    let tree = Tree::new()
        .file("/Prog", b"p")
        .attr("/Prog", "acorn.filetype", b"ffb")
        .file("/Stamped", b"s")
        .attr("/Stamped", "acorn.filetype", b"ff8")
        .attr("/Stamped", "acorn.datestamp", b"123456789a")
        .file("/Retyped", b"r")
        .attr("/Retyped", "acorn.loadaddr", &acorn::addr_to_value(typed.0))
        .attr("/Retyped", "acorn.execaddr", &acorn::addr_to_value(typed.1))
        .attr("/Retyped", "acorn.filetype", b"fff");
    let mut server = server(&tree, true);
    assert_eq!(
        filetype(&object(&mut server, b"Prog")),
        0xFFB,
        "the type alone"
    );
    let stamped = object(&mut server, b"Stamped");
    assert_eq!(
        (stamped.load, stamped.exec),
        typed,
        "the type and its stamp"
    );
    let retyped = object(&mut server, b"Retyped");
    assert_eq!(filetype(&retyped), 0xFFF, "the type the desktop shows");
    assert_eq!(retyped.exec, typed.1, "the words' stamp kept");
}

/// An object with no RISC OS words is shown stamped as a RISC OS clock
/// reading its modification time stamps it, and unset where the stamp holds
/// no such time: listed and read either way, never refused.
#[test]
fn a_native_objects_time_is_shown_as_a_clock_reading_it_stamps_it() {
    let modified = Time64::new(1_765_000_000, 123_456_789).expect("a time");
    let ancient = Time64::from_secs(-3_000_000_000);
    let tree = Tree::new()
        .file("/Notes", b"n")
        .stamped("/Notes", modified, modified)
        .dir("/Folder")
        .stamped("/Folder", modified, modified)
        .file("/Ancient", b"a")
        .stamped("/Ancient", ancient, ancient);
    let mut server = server(&tree, true);
    let floored = Time64::new(1_765_000_000, 120_000_000).expect("a time");
    let centiseconds = acorn::time64_to_centiseconds(floored).expect("held exactly");
    let shown = acorn::encode_typed(acorn::Filetype::DATA, centiseconds).expect("a stamp");
    for path in [&b"Notes"[..], b"Folder"] {
        let object = object(&mut server, path);
        assert_eq!((object.load, object.exec), shown, "{path:?}");
    }
    let unset = acorn::encode_typed(acorn::Filetype::DATA, 0).expect("a stamp");
    let old = object(&mut server, b"Ancient");
    assert_eq!((old.load, old.exec), unset, "before 1900");
    assert_eq!(
        names(&mut server, b""),
        [&b"Ancient"[..], b"Folder", b"Notes"],
        "each listed"
    );
}

/// A file's metadata written through HostFS is kept as every `acorn.*` key
/// the object carries, so a reader of any of them sees the same type.
#[test]
fn written_metadata_leaves_no_key_contradicting_the_words() {
    let absolute = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFF8), 0x12_3456_789A)
        .expect("a stamp");
    let text = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFFF), 0x12_3456_789A)
        .expect("a stamp");
    let tree = Tree::new()
        .file("/!Run", b"r")
        .attr("/!Run", "acorn.loadaddr", &acorn::addr_to_value(absolute.0))
        .attr("/!Run", "acorn.execaddr", &acorn::addr_to_value(absolute.1))
        .attr("/!Run", "acorn.filetype", b"ff8")
        .attr("/!Run", "acorn.datestamp", b"123456789a");
    let mut server = server(&tree, true);
    let write = |server: &mut Server<Handle>, (load, exec): (u32, u32)| {
        ask(
            server,
            &Request::WriteInfo {
                root: 0,
                path: b"!Run",
                load,
                exec,
                attributes: 0x03,
            },
        )
    };
    assert_eq!(write(&mut server, text), Reply::Done);
    assert_eq!(
        tree.attr_of("/!Run", "acorn.filetype").as_deref(),
        Some(&b"fff"[..]),
        "retyped where the desktop reads it"
    );
    assert_eq!(filetype(&object(&mut server, b"!Run")), 0xFFF);
    assert_eq!(write(&mut server, (0x8000, 0x8000)), Reply::Done);
    assert_eq!(
        (
            tree.attr_of("/!Run", "acorn.filetype"),
            tree.attr_of("/!Run", "acorn.datestamp")
        ),
        (None, None),
        "an untyped object carries neither"
    );
    let untyped = object(&mut server, b"!Run");
    assert_eq!((untyped.load, untyped.exec), (0x8000, 0x8000));
}

#[test]
fn a_link_to_a_directory_is_not_shown_and_one_to_a_file_is_that_file() {
    let tree = Tree::new()
        .dir("/Old")
        .dir("/Current")
        .file("/Current/x", b"kept")
        .link("/Old/cur", "../Current")
        .link("/Old/loop", ".")
        .link("/Old/note", "../Current/x")
        .link("/Old/gone", "../Nowhere");
    let mut server = server(&tree, true);
    assert_eq!(
        names(&mut server, b"Old"),
        [b"note".to_vec()],
        "no walk goes through a link to a directory, or to nothing"
    );
    assert_eq!(object(&mut server, b"Old.cur"), Object::NOTHING);
    assert_eq!(object(&mut server, b"Old.loop"), Object::NOTHING);
    assert_eq!(
        object(&mut server, b"Old.note").length,
        4,
        "a link to a file read as that file"
    );
    assert_eq!(
        object(&mut server, b"Old.cur.x").length,
        4,
        "a path named through one still leads where it does"
    );
}

#[test]
fn a_name_is_found_ignoring_case_an_exact_one_first_and_never_guessed() {
    let tree = Tree::new()
        .file("/ReadMe", b"1")
        .file("/Both", b"2")
        .file("/BOTH", b"3")
        .file("/Twin", b"4")
        .file("/twin", b"5");
    let mut server = server(&tree, true);
    assert_eq!(object(&mut server, b"readme").length, 1, "case ignored");
    assert_eq!(
        read(&mut server, b"both"),
        Reply::Refused(Refusal::Ambiguous),
        "two, neither exact"
    );
    assert_eq!(
        object(&mut server, b"Twin").kind,
        Kind::File,
        "an exact match wins"
    );
    assert_eq!(read(&mut server, b"a b"), Reply::Refused(Refusal::BadName));
}

/// A path that leads nowhere — a directory missing, a file gone through, a
/// wildcard FileSwitch matched to nothing, a leaf that crosses to `.` — reads
/// and deletes as nothing, as FileCore finds nothing there; an object to be
/// made there is refused as not found, and one a wildcard names as one.
#[test]
fn a_path_to_nowhere_is_nothing_to_read_or_delete_and_nowhere_to_make() {
    let tree = Tree::new().file("/AFile,ffd", b"data");
    let mut server = server(&tree, true);
    for path in [
        &b"NoDir.File"[..],
        b"AFile.Inside",
        b"#NoMatch",
        b"NoDir.#X",
        b"N*D.File",
        b"/",
    ] {
        assert_eq!(
            read(&mut server, path),
            Reply::Object(Object::NOTHING),
            "read {path:?}"
        );
        assert_eq!(
            ask(&mut server, &Request::Delete { root: 0, path }),
            Reply::Object(Object::NOTHING),
            "delete {path:?}"
        );
    }
    for path in [&b"NoDir.New"[..], b"AFile.New"] {
        let made = Request::Create {
            root: 0,
            path,
            load: 0,
            exec: 0,
            length: 0,
        };
        assert_eq!(
            ask(&mut server, &made),
            Reply::Refused(Refusal::NotFound),
            "{path:?}"
        );
        let dir = Request::CreateDir {
            root: 0,
            path,
            load: 0,
            exec: 0,
        };
        assert_eq!(
            ask(&mut server, &dir),
            Reply::Refused(Refusal::NotFound),
            "{path:?}"
        );
    }
    let wild = Request::Create {
        root: 0,
        path: b"#New",
        load: 0,
        exec: 0,
        length: 0,
    };
    assert_eq!(ask(&mut server, &wild), Reply::Refused(Refusal::Wild));
    for (to, refusal) in [
        (&b"#Else"[..], Refusal::Wild),
        (b"NoDir.Else", Refusal::NotFound),
        (b"AFile.Else", Refusal::NotFound),
    ] {
        let rename = Request::Rename {
            root: 0,
            from: b"AFile",
            to,
        };
        assert_eq!(ask(&mut server, &rename), Reply::Refused(refusal), "{to:?}");
    }
    let dot = Request::Create {
        root: 0,
        path: b"/",
        load: 0,
        exec: 0,
        length: 0,
    };
    assert_eq!(
        ask(&mut server, &dot),
        Reply::Refused(Refusal::BadName),
        "a leaf no directory can hold as an entry"
    );
    assert_eq!(tree.names("/"), ["AFile,ffd"], "nothing made, nothing gone");
}

#[test]
fn a_listing_names_what_risc_os_can_in_order_a_page_at_a_time() {
    let tree = Tree::new()
        .file("/beta", b"")
        .file("/Alpha,fff", b"")
        .file("/my file", b"")
        .file("/no\u{a0}break", b"")
        .file("/wild*card", b"")
        .file("/gamma.txt", b"")
        .dir("/Delta");
    let mut server = server(&tree, true);
    assert_eq!(
        names(&mut server, b""),
        [
            &b"Alpha"[..],
            b"beta",
            b"Delta",
            b"gamma/txt",
            b"my\xA0file"
        ],
        "suffix off, a space a hard space, unholdable names left out, ordered ignoring case"
    );
    assert_eq!(
        object(&mut server, b"MY\xA0FILE").kind,
        Kind::File,
        "found by its hard space"
    );
    let Reply::Entries { next, entries } = ask(
        &mut server,
        &Request::List {
            root: 0,
            path: b"",
            offset: 1,
            count: 2,
        },
    ) else {
        panic!("a page");
    };
    assert_eq!((next, entries.len()), (3, 2));
    let page = |server: &mut Server<Handle>, offset| match ask(
        server,
        &Request::List {
            root: 0,
            path: b"",
            offset,
            count: 2,
        },
    ) {
        Reply::Entries { next, entries } => (next, entries.len()),
        other => panic!("a page: {other:?}"),
    };
    let (next, read) = page(&mut server, 3);
    assert!(read > 0, "the last entries");
    assert_eq!(
        page(&mut server, next),
        (u32::MAX, 0),
        "only a page that finds none left ends the listing, as RISC OS 5.30's HostFS ends one"
    );
}

#[test]
fn a_file_is_opened_read_written_and_restamped_as_it_closes() {
    let tree = Tree::new().file("/data", b"abcdef");
    let mut server = server(&tree, true);
    let Reply::Opened {
        handle,
        extent,
        writable,
        ..
    } = ask(
        &mut server,
        &Request::Open {
            root: 0,
            path: b"data",
            update: true,
        },
    )
    else {
        panic!("opened");
    };
    assert_eq!((extent, writable), (6, true));
    assert_eq!(
        bytes(&mut server, handle, 2, 10),
        Ok(b"cdef".to_vec()),
        "fewer bytes only at the end"
    );
    assert_eq!(
        ask(
            &mut server,
            &Request::WriteBytes {
                handle,
                offset: 6,
                bytes: b"gh"
            }
        ),
        Reply::Wrote(2)
    );
    assert_eq!(
        ask(&mut server, &Request::SetExtent { handle, extent: 7 }),
        Reply::Done
    );
    let stamp = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFFF), 0x55_0000_0000)
        .expect("a stamp");
    assert_eq!(
        ask(
            &mut server,
            &Request::Close {
                handle,
                stamp: Some(stamp)
            }
        ),
        Reply::Done
    );
    assert_eq!(tree.bytes("/data"), Some(b"abcdefg".to_vec()));
    let kept = object(&mut server, b"data");
    assert_eq!(
        (kept.load, kept.exec),
        stamp,
        "kept as the volume's attributes"
    );
    assert_eq!(
        bytes(&mut server, handle, 0, 1),
        Err(Refusal::Unknown),
        "a closed handle reaches nothing"
    );
    assert_eq!(
        bytes(&mut server, handle ^ 0x100, 0, 1),
        Err(Refusal::Unknown),
        "nor one of another session"
    );
}

/// The file `path` on `root` opened to be written, its handle.
fn opened_for_update(server: &mut Server<Handle>, root: u32, path: &[u8]) -> u32 {
    match ask(
        server,
        &Request::Open {
            root,
            path,
            update: true,
        },
    ) {
        Reply::Opened { handle, .. } => handle,
        other => panic!("{path:?} opened: {other:?}"),
    }
}

/// The load and execution words of type `filetype` stamped `centiseconds`.
fn typed(filetype: u16, centiseconds: u64) -> (u32, u32) {
    acorn::encode_typed(acorn::Filetype::from_low_bits(filetype), centiseconds).expect("a stamp")
}

/// The file on `handle` closed, restamped `stamp`.
fn closed(server: &mut Server<Handle>, handle: u32, stamp: (u32, u32)) -> Reply<'static> {
    ask(
        server,
        &Request::Close {
            handle,
            stamp: Some(stamp),
        },
    )
}

fn deleted(server: &mut Server<Handle>, path: &[u8]) -> bool {
    matches!(
        ask(server, &Request::Delete { root: 0, path }),
        Reply::Object(Object {
            kind: Kind::File,
            ..
        })
    )
}

fn renamed(server: &mut Server<Handle>, from: &[u8], to: &[u8]) -> Reply<'static> {
    ask(server, &Request::Rename { root: 0, from, to })
}

/// Recorded on RISC OS 5.30's HostFS: a file deleted while open still
/// closes, and nothing is named for it again.
#[test]
fn a_file_deleted_while_open_still_closes() {
    let tree = Tree::new().file("/data", b"abc");
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    assert!(deleted(&mut server, b"data"), "deleted while open");
    assert_eq!(
        closed(&mut server, handle, typed(0xFFD, 0x55_0000_0000)),
        Reply::Done
    );
    assert_eq!(
        bytes(&mut server, handle, 0, 1),
        Err(Refusal::Unknown),
        "its handle let go"
    );
    assert!(!tree.exists("/data"), "nothing named for it again");
}

/// Recorded on RISC OS 5.30's HostFS: a file renamed while open is restamped
/// as it closes where it now lies.
#[test]
fn a_file_renamed_while_open_is_read_and_restamped_where_it_lies() {
    let tree = Tree::new().file("/data", b"abc");
    let mut server = server(&tree, true);
    let made = typed(0x123, 0x11_0000_0000);
    assert_eq!(
        ask(
            &mut server,
            &Request::WriteInfo {
                root: 0,
                path: b"data",
                load: made.0,
                exec: made.1,
                attributes: OWNER_READ | OWNER_WRITE,
            }
        ),
        Reply::Done
    );
    let handle = opened_for_update(&mut server, 0, b"data");
    assert_eq!(renamed(&mut server, b"data", b"moved"), Reply::Done);
    assert_eq!(
        ask(&mut server, &Request::ReadOpen { handle }),
        Reply::Object(object(&mut server, b"moved")),
        "the file itself, not what its old name finds"
    );
    let renewed = typed(0x123, 0x22_0000_0000);
    assert_eq!(closed(&mut server, handle, renewed), Reply::Done);
    let moved = object(&mut server, b"moved");
    assert_eq!((moved.load, moved.exec), renewed);
}

/// On a volume that keeps no RISC OS metadata, a file renamed while open is
/// typed by the name it was opened under, restamped where it lies, and
/// refuses a stamp of another type, which no name it is known by can keep.
#[test]
fn a_file_renamed_while_open_on_a_volume_keeping_no_metadata_keeps_its_suffix() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .file("/data,123", b"abc");
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    assert_eq!(renamed(&mut server, b"data", b"moved"), Reply::Done);
    let Reply::Object(open) = ask(&mut server, &Request::ReadOpen { handle }) else {
        panic!("what the open file is");
    };
    assert_eq!(filetype(&open), 0x123);
    assert_eq!(
        closed(&mut server, handle, typed(0xFFF, 0x22_0000_0000)),
        Reply::Refused(Refusal::Unrepresentable),
        "never dropped"
    );
    let renewed = typed(0x123, 0x22_0000_0000);
    assert_eq!(
        closed(&mut server, handle, renewed),
        Reply::Done,
        "a refused close leaves the file open"
    );
    let moved = object(&mut server, b"moved");
    assert_eq!((moved.load, moved.exec), renewed);
    assert!(tree.exists("/moved,123"), "{:?}", tree.names("/"));
}

/// Recorded on RISC OS 5.30's HostFS: the close of a file deleted while open
/// stamps that file, never another made under its name since.
#[test]
fn a_file_made_under_the_name_of_one_open_keeps_its_own_stamp() {
    let tree = Tree::new().file("/data", b"abc");
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    assert!(deleted(&mut server, b"data"));
    let theirs = typed(0x456, 0x11_0000_0000);
    assert_eq!(
        ask(
            &mut server,
            &Request::Create {
                root: 0,
                path: b"data",
                load: theirs.0,
                exec: theirs.1,
                length: 3
            }
        ),
        Reply::Done
    );
    assert_eq!(
        closed(&mut server, handle, typed(0xFFD, 0x22_0000_0000)),
        Reply::Done
    );
    let made = object(&mut server, b"data");
    assert_eq!((made.load, made.exec), theirs);
}

/// On a volume that keeps no RISC OS metadata, the close of a file deleted
/// while open leaves the name of one made under its name since as it was:
/// that name gives the other file's type.
#[test]
fn a_file_made_under_the_name_of_one_open_keeps_its_suffix_on_a_volume_keeping_no_metadata() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .file("/data,123", b"abc");
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    assert!(deleted(&mut server, b"data"));
    let theirs = typed(0x456, 0x11_0000_0000);
    assert_eq!(
        ask(
            &mut server,
            &Request::Create {
                root: 0,
                path: b"data",
                load: theirs.0,
                exec: theirs.1,
                length: 3
            }
        ),
        Reply::Done
    );
    assert_eq!(
        closed(&mut server, handle, typed(0x123, 0x22_0000_0000)),
        Reply::Done
    );
    assert_eq!(tree.names("/"), ["data,456"]);
    let made = object(&mut server, b"data");
    assert_eq!((made.load, made.exec), theirs);
}

/// A name another node takes between the close finding it and renaming it
/// to give the closing file's type is left as it is.
#[test]
fn a_close_never_retypes_a_name_another_node_took_meanwhile() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .file("/data", b"abc");
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    tree.before_line(
        "rename /data -> /data,123",
        Box::new(|tree: &Tree| {
            tree.rename("/data", "/aside");
            tree.write("/data", b"theirs");
        }),
    );
    assert_eq!(
        closed(&mut server, handle, typed(0x123, 0x22_0000_0000)),
        Reply::Refused(Refusal::Failed)
    );
    assert_eq!(tree.bytes("/data"), Some(b"theirs".to_vec()));
    assert_eq!(
        ask(
            &mut server,
            &Request::Close {
                handle,
                stamp: None
            }
        ),
        Reply::Done,
        "the refused close left it open"
    );
}

/// `/edit` of `tree` handed over to `server` again as `!Edit`, read-only.
fn edit_handed_over_again_read_only(server: &mut Server<Handle>, tree: &Tree) {
    let mut adding = server.adding();
    assert_eq!(
        adding.add_root(given(tree, "/edit", "!Edit", false), node(7)),
        Ok(placed(b"!Edit", b"!Edit"))
    );
    adding.commit();
}

/// A close changes no name in a folder handed over again read-only: a type
/// only a suffix could give is refused as protected, the file left open, and
/// a type its name gives still closes it.
#[test]
fn a_close_renames_nothing_in_a_folder_handed_over_again_read_only() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .dir("/edit")
        .file("/edit/data,123", b"abc");
    let mut server = holding_edit(&tree);
    let handle = opened_for_update(&mut server, 1, b"!Edit.data");
    edit_handed_over_again_read_only(&mut server, &tree);
    assert_eq!(
        closed(&mut server, handle, typed(0xFFF, 0x22_0000_0000)),
        Reply::Refused(Refusal::WriteProtected)
    );
    assert_eq!(tree.names("/edit"), ["data,123"]);
    assert_eq!(
        closed(&mut server, handle, typed(0x123, 0x22_0000_0000)),
        Reply::Done,
        "the refused close left it open"
    );
}

/// A file open to be written when its folder is handed over again read-only
/// keeps the access it was opened with: its close still stamps it.
#[test]
fn a_file_open_when_its_folder_is_handed_over_again_read_only_is_still_stamped() {
    let tree = Tree::new().dir("/edit").file("/edit/data", b"abc");
    let mut server = holding_edit(&tree);
    let handle = opened_for_update(&mut server, 1, b"!Edit.data");
    edit_handed_over_again_read_only(&mut server, &tree);
    let stamp = typed(0xFFD, 0x22_0000_0000);
    assert_eq!(closed(&mut server, handle, stamp), Reply::Done);
    let path = b"!Edit.data";
    let Reply::Object(data) = ask(&mut server, &Request::Read { root: 1, path }) else {
        panic!("the file");
    };
    assert_eq!((data.load, data.exec), stamp);
    assert_eq!(tree.names("/edit"), ["data"]);
}

/// A rename moves only the node whose lock it checked: another put under the
/// name meanwhile is left where it is.
#[test]
fn a_rename_never_moves_a_node_other_than_the_one_it_checked() {
    let tree = Tree::new().file("/A", b"a");
    let mut server = server(&tree, true);
    tree.before_line(
        "rename /A -> /B",
        Box::new(|tree: &Tree| {
            tree.rename("/A", "/aside");
            tree.write("/A", b"theirs");
        }),
    );
    assert_eq!(
        renamed(&mut server, b"A", b"B"),
        Reply::Refused(Refusal::Failed)
    );
    assert_eq!(tree.bytes("/A"), Some(b"theirs".to_vec()));
    assert!(!tree.exists("/B"), "{:?}", tree.names("/"));
}

/// A file another program renames or removes while the session holds it
/// open still closes, the stamp given to the file itself.
#[test]
fn a_file_renamed_or_removed_beneath_the_session_still_closes() {
    let tree = Tree::new().file("/a", b"a").file("/b", b"b");
    let mut server = server(&tree, true);
    let a = opened_for_update(&mut server, 0, b"a");
    let b = opened_for_update(&mut server, 0, b"b");
    tree.rename("/a", "/elsewhere");
    tree.remove("/b");
    let renewed = typed(0xFFD, 0x22_0000_0000);
    assert_eq!(closed(&mut server, a, renewed), Reply::Done);
    assert_eq!(closed(&mut server, b, renewed), Reply::Done);
    let moved = object(&mut server, b"elsewhere");
    assert_eq!((moved.load, moved.exec), renewed);
}

/// A stamp the volume refuses leaves the file open, its handle still naming
/// it, so a close asked again can finish.
#[test]
fn a_refused_stamp_leaves_the_file_open_to_be_closed_again() {
    let tree = Tree::new()
        .file("/data", b"abc")
        .refuse("attr_set /data", Errno::NoSpace);
    let mut server = server(&tree, true);
    let handle = opened_for_update(&mut server, 0, b"data");
    let renewed = typed(0xFFD, 0x22_0000_0000);
    assert_eq!(
        closed(&mut server, handle, renewed),
        Reply::Refused(Refusal::DiscFull)
    );
    assert_eq!(
        bytes(&mut server, handle, 0, 3),
        Ok(b"abc".to_vec()),
        "still open"
    );
    tree.rename("/data", "/kept");
    assert_eq!(closed(&mut server, handle, renewed), Reply::Done);
    let kept = object(&mut server, b"kept");
    assert_eq!((kept.load, kept.exec), renewed);
}

#[test]
fn a_read_only_root_refuses_every_change() {
    let tree = Tree::new().file("/data", b"x");
    let mut server = server(&tree, false);
    assert_eq!(
        ask(
            &mut server,
            &Request::Open {
                root: 0,
                path: b"data",
                update: true
            }
        ),
        Reply::Refused(Refusal::WriteProtected)
    );
    for request in [
        Request::Create {
            root: 0,
            path: b"New",
            load: 0,
            exec: 0,
            length: 0,
        },
        Request::CreateDir {
            root: 0,
            path: b"Dir",
            load: 0,
            exec: 0,
        },
        Request::WriteInfo {
            root: 0,
            path: b"data",
            load: 0,
            exec: 0,
            attributes: 0,
        },
        Request::Delete {
            root: 0,
            path: b"data",
        },
        Request::Rename {
            root: 0,
            from: b"data",
            to: b"other",
        },
    ] {
        assert_eq!(
            ask(&mut server, &request),
            Reply::Refused(Refusal::WriteProtected),
            "{request:?}"
        );
    }
    assert_eq!(tree.names("/"), ["data"]);
}

#[test]
fn a_volume_that_keeps_no_risc_os_metadata_keeps_a_type_as_a_suffix() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .dir("/d");
    let mut server = server(&tree, true);
    let typed = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFF9), 0x55_0000_0000)
        .expect("a stamp");
    assert_eq!(
        ask(
            &mut server,
            &Request::Create {
                root: 0,
                path: b"Pic",
                load: typed.0,
                exec: typed.1,
                length: 4
            }
        ),
        Reply::Done
    );
    assert!(tree.exists("/Pic,ff9"), "{:?}", tree.names("/"));
    assert_eq!(filetype(&object(&mut server, b"Pic")), 0xFF9);
    let text = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFFF), 0x55_0000_0000)
        .expect("a stamp");
    assert_eq!(
        ask(
            &mut server,
            &Request::Create {
                root: 0,
                path: b"note/txt",
                load: text.0,
                exec: text.1,
                length: 0
            }
        ),
        Reply::Done
    );
    assert!(
        tree.exists("/note.txt"),
        "a name that already says its type keeps no suffix"
    );
    assert_eq!(
        ask(
            &mut server,
            &Request::Create {
                root: 0,
                path: b"Code",
                load: 0x8000,
                exec: 0x8000,
                length: 0
            }
        ),
        Reply::Refused(Refusal::Unrepresentable),
        "an untyped stamp nothing keeps is refused, never dropped"
    );
}

#[test]
fn objects_are_deleted_and_renamed_as_risc_os_asks() {
    let tree = Tree::new()
        .file("/A", b"a")
        .file("/Locked", b"l")
        .attr("/Locked", "acorn.attr", b"LWR/")
        .file("/Full/inside", b"i")
        .file("/Pic,ff9", b"p");
    let mut server = server(&tree, true);
    assert_eq!(
        ask(
            &mut server,
            &Request::Delete {
                root: 0,
                path: b"Full"
            }
        ),
        Reply::Refused(Refusal::NotEmpty)
    );
    let Reply::Object(gone) = ask(
        &mut server,
        &Request::Delete {
            root: 0,
            path: b"a",
        },
    ) else {
        panic!("the deleted object");
    };
    assert_eq!((gone.kind, gone.length), (Kind::File, 1));
    assert!(!tree.exists("/A"));
    assert_eq!(
        ask(
            &mut server,
            &Request::Delete {
                root: 0,
                path: b"Gone"
            }
        ),
        Reply::Object(Object::NOTHING)
    );
    assert_eq!(
        ask(
            &mut server,
            &Request::Delete {
                root: 0,
                path: b"Locked"
            }
        ),
        Reply::Refused(Refusal::Locked)
    );
    assert!(tree.exists("/Locked"));
    assert_eq!(
        ask(
            &mut server,
            &Request::Rename {
                root: 0,
                from: b"Pic",
                to: b"Full"
            }
        ),
        Reply::Refused(Refusal::Exists)
    );
    assert_eq!(
        ask(
            &mut server,
            &Request::Rename {
                root: 0,
                from: b"Pic",
                to: b"Picture"
            }
        ),
        Reply::Done
    );
    assert!(tree.exists("/Picture,ff9"), "a renamed file keeps its type");
    assert_eq!(
        ask(
            &mut server,
            &Request::Rename {
                root: 0,
                from: b"picture",
                to: b"PICTURE"
            }
        ),
        Reply::Done
    );
    assert!(
        tree.exists("/PICTURE,ff9"),
        "a change of case alone is a rename"
    );
}

#[test]
fn a_volumes_space_is_its_own() {
    let tree = Tree::new().file("/f", &[0; 1024]);
    let mut server = server(&tree, true);
    let Reply::Space { free, total } = ask(&mut server, &Request::Space { root: 0 }) else {
        panic!("its space");
    };
    assert!(free < total, "{free} of {total}");
    assert_eq!(
        ask(&mut server, &Request::Space { root: 9 }),
        Reply::Refused(Refusal::Unknown)
    );
}

/// The version `path`'s open gives, none where its volume names none.
fn version(server: &mut Server<Handle>, path: &[u8]) -> Option<Version> {
    let Reply::Opened {
        handle, version, ..
    } = ask(
        server,
        &Request::Open {
            root: 0,
            path,
            update: false,
        },
    )
    else {
        panic!("opened {path:?}");
    };
    assert_eq!(
        ask(
            server,
            &Request::Close {
                handle,
                stamp: None
            }
        ),
        Reply::Done
    );
    version
}

#[test]
fn an_open_names_the_version_of_the_data_it_opened() {
    let tree = Tree::new().file("/data", b"one");
    let mut server = server(&tree, true);
    assert_eq!(
        version(&mut server, b"data"),
        None,
        "a file whose volume names no version of it"
    );
    tree.write("/data", b"two");
    let first = version(&mut server, b"data").expect("a version");
    assert_eq!(
        version(&mut server, b"data"),
        Some(first),
        "unchanged, the same version"
    );
    tree.write("/data", b"three");
    let second = version(&mut server, b"data").expect("a version");
    assert_ne!(first, second, "changed, another");
    assert_eq!(
        (first.volume, first.node),
        (second.volume, second.node),
        "of the one file"
    );
}

#[test]
fn a_files_attributes_decide_how_it_may_be_opened_and_saved_over() {
    let tree = Tree::new()
        .file("/Shut", b"s")
        .attr("/Shut", "acorn.attr", b"/")
        .file("/Fixed", b"f")
        .attr("/Fixed", "acorn.attr", b"LR/")
        .file("/ReadOnly", b"r")
        .attr("/ReadOnly", "acorn.attr", b"R/r");
    let mut server = server(&tree, true);
    assert_eq!(
        ask(
            &mut server,
            &Request::Open {
                root: 0,
                path: b"Shut",
                update: false
            }
        ),
        Reply::Refused(Refusal::AccessViolation),
        "no read access"
    );
    assert_eq!(
        ask(
            &mut server,
            &Request::Open {
                root: 0,
                path: b"ReadOnly",
                update: true
            }
        ),
        Reply::Refused(Refusal::AccessViolation),
        "no write access"
    );
    let typed = acorn::encode_typed(acorn::Filetype::from_low_bits(0xFFF), 0x55_0000_0000)
        .expect("a stamp");
    for (path, refusal) in [
        (&b"Fixed"[..], Refusal::Locked),
        (b"ReadOnly", Refusal::AccessViolation),
    ] {
        assert_eq!(
            ask(
                &mut server,
                &Request::Create {
                    root: 0,
                    path,
                    load: typed.0,
                    exec: typed.1,
                    length: 0
                }
            ),
            Reply::Refused(refusal),
            "{path:?}"
        );
    }
    assert_eq!(
        ask(
            &mut server,
            &Request::Rename {
                root: 0,
                from: b"Fixed",
                to: b"Moved"
            }
        ),
        Reply::Refused(Refusal::Locked)
    );
    assert_eq!(
        (tree.bytes("/Fixed"), tree.bytes("/ReadOnly")),
        (Some(b"f".to_vec()), Some(b"r".to_vec()))
    );
}

#[test]
fn a_save_nothing_can_keep_leaves_the_file_it_would_replace_and_makes_none() {
    let tree = Tree::new()
        .refuses_attr("acorn.loadaddr", Errno::NotSupported)
        .file("/Code", b"precious");
    let mut server = server(&tree, true);
    for path in [&b"Code"[..], b"Fresh"] {
        assert_eq!(
            ask(
                &mut server,
                &Request::Create {
                    root: 0,
                    path,
                    load: 0x8000,
                    exec: 0x8000,
                    length: 4
                }
            ),
            Reply::Refused(Refusal::Unrepresentable),
            "{path:?}"
        );
    }
    assert_eq!(
        tree.bytes("/Code"),
        Some(b"precious".to_vec()),
        "not emptied"
    );
    assert_eq!(tree.names("/"), ["Code"], "nothing made");
}

/// The server's reply to a reveal of `path` beneath `root`, and the node the
/// revealer was handed, its revealer accepting every directory.
fn revealed(
    server: &mut Server<Handle>,
    root: u32,
    path: &[u8],
) -> (Reply<'static>, Option<tairix_abi::FileId>) {
    let request = Request::Reveal { root, path };
    let mut bytes = Vec::new();
    request.encode(&mut bytes);
    let mut out = Vec::new();
    let mut handed = None;
    server.serve_revealing(&bytes, &mut out, &mut |dir| {
        handed = Some(
            tairix_fscopy::tree::Node::stat(dir)
                .map_err(|_| Refusal::Failed)?
                .id,
        );
        Ok(())
    });
    let reply = match Reply::decode(&out, &request).expect("a reply that answers the request") {
        Reply::Done => Reply::Done,
        Reply::Refused(refusal) => Reply::Refused(refusal),
        other => panic!("{other:?}"),
    };
    (reply, handed)
}

/// The server tells of each request whether it writes, the front end moving a
/// program to machine mode only while none of its has: one refused counts, as
/// a change may be part made, and one that does not decode does not.
#[test]
fn the_server_says_whether_what_it_served_writes() {
    let tree = Tree::new().file("/Note", b"text");
    let mut server = server(&tree, true);
    let mut writes = |request: &[u8]| {
        server.serve_revealing(request, &mut Vec::new(), &mut |_| Err(Refusal::Failed))
    };
    let mut asked = |request: Request<'_>| {
        let mut bytes = Vec::new();
        request.encode(&mut bytes);
        writes(&bytes)
    };
    let path = b"Note";
    assert!(!asked(Request::Read { root: 0, path }));
    assert!(asked(Request::Delete { root: 0, path }));
    assert!(asked(Request::Delete { root: 0, path }), "none to delete");
    assert!(!writes(b"\xFF"));
}

#[test]
fn a_reveal_hands_its_revealer_the_directory_named_and_refuses_anything_else() {
    let tree = Tree::new().dir("/Apps/Sub").file("/Note", b"text");
    let id_of = |path: &str| {
        let dir = tree.open_dir(path, false).expect("a directory");
        tairix_fscopy::tree::Node::stat(&dir)
            .expect("its status")
            .id
    };
    let mut server = server(&tree, true);
    assert_eq!(
        revealed(&mut server, 0, b"apps.sub"),
        (Reply::Done, Some(id_of("/Apps/Sub"))),
        "its case the server's to match"
    );
    assert_eq!(
        revealed(&mut server, 0, b""),
        (Reply::Done, Some(id_of("/"))),
        "the root itself"
    );
    assert_eq!(
        revealed(&mut server, 0, b"Note"),
        (Reply::Refused(Refusal::NotADirectory), None)
    );
    assert_eq!(
        revealed(&mut server, 0, b"Nowhere"),
        (Reply::Refused(Refusal::NotFound), None)
    );
    assert_eq!(
        revealed(&mut server, 1, b""),
        (Reply::Refused(Refusal::Failed), None),
        "Transfer is no folder of the desktop's"
    );
    assert_eq!(
        revealed(&mut server, 7, b""),
        (Reply::Refused(Refusal::Unknown), None)
    );
    let request = Request::Reveal {
        root: 0,
        path: b"Apps",
    };
    assert_eq!(
        ask(&mut server, &request),
        Reply::Refused(Refusal::Failed),
        "a server asked to reveal with no revealer"
    );
}
