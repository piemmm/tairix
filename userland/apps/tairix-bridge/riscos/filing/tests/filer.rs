//! The Filer family, held to what genuine RISC OS 5.30 was probed doing:
//! each command's syntax and refusals, `*Filer_OpenDir` showing a directory
//! of the session's discs through the desktop's reveal and saying in a box
//! one it cannot read or show, and the `Desktop_` commands refused.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{command, kernel_on};
use tairix_fscopy::fixture::{Handle, Tree};
use tairix_fscopy::tree::Roots;
use tairix_riscos_filing::hostfs::protocol::{Reply, Request};
use tairix_riscos_filing::hostfs::server::{Given, Server};
use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::desktop::error_box::ErrorBox;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::os::{Ending, Fail, Host, Kernel, Os, Pulse};
use tairix_riscos_kernel::relay::{Relayed, Side};

const SYNTAX: u32 = 0xDC;
const NOT_FOUND: u32 = 0xD6;
const UNKNOWN_OPERAND: u32 = 0x168;

/// The desktop as a test sees it: the directories it was asked to show,
/// each its root and path, and the boxes it was asked to show.
#[derive(Default)]
struct Desktop {
    revealed: Vec<(u32, Vec<u8>)>,
    boxes: Vec<ErrorBox>,
}

/// A host serving the session's discs, and showing its boxes and reveals.
struct Serving {
    server: Server<Handle>,
    desktop: Rc<RefCell<Desktop>>,
}

impl Host for Serving {
    fn monotonic(&mut self) -> Moment {
        Moment::START
    }

    fn real_time(&mut self) -> u64 {
        common::served::NOW
    }

    fn pulse(&mut self) -> Pulse {
        Pulse::Continue
    }

    fn wait(&mut self, _: Option<Moment>, _: Ending) -> Pulse {
        Pulse::Stop
    }

    fn input(&mut self) -> Option<InputEvent> {
        None
    }

    fn relay(&mut self, side: Side, request: &[u8], reply: &mut Vec<u8>, _: bool) -> Relayed {
        match side {
            Side::Files => {
                let start = reply.len();
                self.server.serve_revealing(request, reply, &mut |_| Ok(()));
                if let Some(asked @ Request::Reveal { root, path }) = Request::decode(request) {
                    if Reply::decode(&reply[start..], &asked) == Some(Reply::Done) {
                        self.desktop
                            .borrow_mut()
                            .revealed
                            .push((root, path.to_vec()));
                    }
                }
                Relayed::Answered
            }
            Side::Desktop => {
                let Some(shown) = ErrorBox::decode(request) else {
                    return Relayed::Failed;
                };
                self.desktop.borrow_mut().boxes.push(shown);
                reply.push(0);
                Relayed::Answered
            }
            Side::Fonts => Relayed::Failed,
        }
    }
}

/// A session whose one disc, `Disc`, is `tree`'s `/disc`, holding a folder
/// `Sub` and a file `Note`.
fn session() -> (Kernel, Rc<RefCell<Desktop>>, Tree) {
    session_of(Tree::new().dir("/disc/Sub").file("/disc/Note,fff", b"text"))
}

/// A session whose one disc, `Disc`, is `tree`'s `/disc`.
fn session_of(tree: Tree) -> (Kernel, Rc<RefCell<Desktop>>, Tree) {
    let given = Given {
        dir: tree.open_dir("/disc", false).expect("the disc"),
        name: "Disc".to_string(),
        writable: true,
    };
    let desktop = Rc::new(RefCell::new(Desktop::default()));
    let host = Serving {
        server: Server::new(None, vec![given], [9; 16], 1),
        desktop: Rc::clone(&desktop),
    };
    (kernel_on(Box::new(host)), desktop, tree)
}

/// The error `line` gives: its number and text.
fn refusal(os: &mut Os<'_>, line: &str) -> Option<(u32, String)> {
    match command(os, line.as_bytes()) {
        Ok(()) => None,
        Err(Fail::Error(block)) => {
            let number = os.read_word(block).expect("its number");
            let (text, _) = os.read_until(block + 4, 256, |b| b == 0).expect("its text");
            Some((number, String::from_utf8_lossy(&text).into_owned()))
        }
        Err(other) => panic!("{line}: {other:?}"),
    }
}

fn refused_with(os: &mut Os<'_>, line: &str) -> Option<u32> {
    refusal(os, line).map(|(number, _)| number)
}

#[test]
fn open_dir_shows_a_directory_of_the_session_s_discs_through_the_desktop_s_reveal() {
    let (mut kernel, desktop, _tree) = session();
    let mut os = kernel.os();
    for line in [
        "Filer_OpenDir HostFS::Disc.$.Sub",
        "Filer_OpenDir HostFS::Disc.$",
        "Filer_OpenDir HostFS::Disc.$.sub 100 200 600 400 -sn -li",
        "Filer_OpenDir HostFS::Disc.$.Sub -x 100 -y 100 -width 300 -height 200",
        "Filer_OpenDir HostFS::Disc.$.Sub a b",
    ] {
        assert_eq!(refusal(&mut os, line), None, "{line}");
    }
    assert_eq!(
        desktop.borrow().revealed,
        [
            (0, b"Sub".to_vec()),
            (0, Vec::new()),
            (0, b"sub".to_vec()),
            (0, b"Sub".to_vec()),
            (0, b"Sub".to_vec()),
        ],
        "its root, then its path beneath it as it was named, its case the server's to match"
    );
    assert!(desktop.borrow().boxes.is_empty());
}

#[test]
fn open_dir_never_reveals_another_directory_for_a_canonical_name_past_the_longest() {
    // The canonical name of the `ff` beneath these runs to its parent's
    // after exactly 1024 bytes, the most a name read whole holds.
    let deep: Vec<String> = (b'a'..=b'e')
        .map(|c| char::from(c).to_string().repeat(201))
        .collect();
    let tree = Tree::new().dir(&format!("/disc/{}/ff", deep.join("/")));
    let (mut kernel, desktop, _tree) = session_of(tree);
    let mut os = kernel.os();
    assert_eq!(refusal(&mut os, "Dir HostFS::Disc.$"), None);
    for leaf in &deep {
        assert_eq!(refusal(&mut os, &format!("Dir {leaf}")), None, "entered");
    }
    assert_eq!(refusal(&mut os, "Filer_OpenDir @.ff"), None);
    let desktop = desktop.borrow();
    assert!(
        desktop
            .revealed
            .iter()
            .all(|(_, path)| path.ends_with(b".ff")),
        "its own directory or none, never its parent in its place"
    );
    assert_eq!(
        desktop.revealed.len() + desktop.boxes.len(),
        1,
        "shown, or said why not"
    );
}

#[test]
fn open_dir_says_in_a_box_from_the_filer_what_it_cannot_read_or_show() {
    let (mut kernel, desktop, _tree) = session();
    let mut os = kernel.os();
    for line in [
        "Filer_OpenDir HostFS::Disc.$.Nowhere",
        "Filer_OpenDir HostFS::Disc.$.Note",
        "Filer_OpenDir Resources:$",
    ] {
        assert_eq!(
            refusal(&mut os, line),
            None,
            "{line}: the command itself goes on"
        );
    }
    let boxes = &desktop.borrow().boxes;
    let said: Vec<String> = boxes
        .iter()
        .map(|shown| String::from_utf8_lossy(&shown.message).into_owned())
        .collect();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(
        said[0].contains("Nowhere") && said[0].contains("not found"),
        "{said:?}"
    );
    assert!(
        said[1].contains("Note") && said[1].contains("is a file"),
        "{said:?}"
    );
    assert!(said[2].starts_with("Resources:$"), "{said:?}");
    assert!(boxes.iter().all(|shown| shown.task == b"Filer"));
    assert!(desktop.borrow().revealed.is_empty());
}

#[test]
fn every_command_takes_the_syntax_risc_os_5_30_s_takes() {
    let (mut kernel, _, _tree) = session();
    let mut os = kernel.os();
    for (line, refused) in [
        ("Filer_OpenDir", Some(SYNTAX)),
        ("Filer_OpenDir HostFS::Disc.$ -bogus", Some(SYNTAX)),
        ("Filer_OpenDir HostFS::Disc.$ -DIRectory", Some(SYNTAX)),
        ("Filer_CloseDir", Some(SYNTAX)),
        ("Filer_CloseDir HostFS::Disc.$", None),
        ("Filer_CloseDir HostFS::Disc.$.Nowhere", None),
        ("Filer_CloseDir HostFS::Disc.$ extra", Some(SYNTAX)),
        ("Filer_Run", Some(SYNTAX)),
        ("Filer_Run -Bogus HostFS::Disc.$.Note", Some(SYNTAX)),
        ("Filer_Run HostFS::Disc.$.Nowhere", Some(NOT_FOUND)),
        ("Filer_Boot", Some(SYNTAX)),
        ("Filer_Boot HostFS::Disc.$.Nowhere", None),
        ("Filer_Truncation", Some(SYNTAX)),
        ("Filer_Truncation 10", Some(SYNTAX)),
        ("Filer_Truncation -LargeIconDisplay", Some(SYNTAX)),
        (
            "Filer_Truncation -LargeIconDisplay x",
            Some(UNKNOWN_OPERAND),
        ),
        (
            "Filer_Truncation -LargeIconDisplay 200 -SmallIconDisplay 300 -FullInfoDisplay 400",
            None,
        ),
        ("Filer_Options", None),
        (
            "Filer_Options -ConfirmAll -ConfirmDeletes -Verbose -Force -Newer -Faster",
            None,
        ),
        ("Filer_Options -c -v -f -n", None),
        ("Filer_Options -cd", Some(SYNTAX)),
        ("Filer_OpenDir HostFS::Disc.$ -l -s -f", None),
        ("Filer_Options -ca", Some(SYNTAX)),
        ("Filer_Options -NumericalSort", Some(SYNTAX)),
        ("Filer_Layout", Some(SYNTAX)),
        ("Filer_Layout -LargeIcons -SortByName -ReverseSort", None),
        ("Filer_Layout -li -sn", None),
        ("Filer_Layout -bogus", Some(SYNTAX)),
        ("Filer_DClickHold", Some(SYNTAX)),
        ("Filer_DClickHold 50", None),
        ("Filer_DClickHold &20", None),
        ("Filer_DClickHold 50 60", Some(SYNTAX)),
        ("Filer_Visibility", None),
        ("Filer_Visibility -IncludeOS", None),
        // RISC OS 5.30 answers these two with a corrupt error block; they
        // are taken as the syntax says.
        ("Filer_Visibility -ExcludeOS", None),
        ("Filer_Visibility -i", None),
        ("Filer_Visibility -bogus", Some(SYNTAX)),
    ] {
        assert_eq!(refused_with(&mut os, line), refused, "{line}");
    }
    let (_, syntax) = refusal(&mut os, "Filer_OpenDir").expect("refused");
    assert!(
        syntax.starts_with("Syntax: *Filer_OpenDir <directory>"),
        "{syntax}"
    );
}

#[test]
fn the_desktop_s_module_tasks_are_refused_as_risc_os_5_30_refuses_them_outside_desktop() {
    let (mut kernel, _, _tree) = session();
    let mut os = kernel.os();
    for (line, said) in [
        ("Desktop_Filer", "Only *Desktop starts the Filer"),
        ("Desktop_RAMFSFiler", "Only *Desktop starts the RAMFSFiler"),
        (
            "Desktop_ResourceFiler",
            "Only *Desktop starts the ResourceFiler",
        ),
    ] {
        assert_eq!(
            refusal(&mut os, line),
            Some((0, said.to_string())),
            "{line}"
        );
    }
}

#[test]
fn the_pinboard_s_commands_are_validated_as_risc_os_5_30_s_and_pin_nothing() {
    let (mut kernel, desktop, _tree) = session();
    let mut os = kernel.os();
    for (line, refused) in [
        ("Pin", Some(SYNTAX)),
        ("Pin HostFS::Disc.$.Note", Some(SYNTAX)),
        ("Pin HostFS::Disc.$.Note 100 100", None),
        ("Pin HostFS::Disc.$.Nowhere 100 100", Some(NOT_FOUND)),
        ("Pin HostFS::Disc.$.Note a b", Some(UNKNOWN_OPERAND)),
        ("Pin HostFS::Disc.$.Note 100 100 extra", Some(SYNTAX)),
        ("BackDrop", None),
        ("BackDrop -Colour &00FF0000 -TextColour &FFFFFF00", None),
        ("BackDrop -Centre", None),
        ("BackDrop -Tile HostFS::Disc.$.Note", None),
        ("BackDrop -Remove", None),
        ("BackDrop -Tile HostFS::Disc.$.Nowhere", Some(NOT_FOUND)),
        ("BackDrop -Colour x", Some(UNKNOWN_OPERAND)),
        ("BackDrop -Centre -Tile", Some(0xB00)),
        ("AddTinyDir", None),
        ("AddTinyDir HostFS::Disc.$", None),
        ("RemoveTinyDir", None),
        ("RemoveTinyDir HostFS::Disc.$", None),
        ("PinboardOptions", None),
        (
            "PinboardOptions -Grid -IconiseStackVertical -TidyStackVertical",
            None,
        ),
        (
            "PinboardOptions -IconiseTo TopLeft -TidyTo bottomright",
            None,
        ),
        ("PinboardOptions -IconiseTo 1", Some(0x1EA)),
        ("PinboardOptions -grid on", None),
        ("PinboardOptions -bogus", Some(0x1EA)),
        ("Pinboard", None),
    ] {
        assert_eq!(refused_with(&mut os, line), refused, "{line}");
    }
    assert_eq!(
        refusal(&mut os, "Desktop_Pinboard"),
        Some((0, "Only *Desktop starts the Pinboard".to_string()))
    );
    assert!(desktop.borrow().revealed.is_empty() && desktop.borrow().boxes.is_empty());
}
