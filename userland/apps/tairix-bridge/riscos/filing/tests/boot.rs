//! The boot sequence on the user's own disc, served by HostFS: `!Boot` laid
//! out where the disc has none, the boot and choices variables set, then
//! `PreDesktop` obeyed and each object in `PreDesk` run, every failure kept
//! and the boot going on, as a program it starts exits.

mod common;

use common::served::{session, session_with};
use common::{command, run_out, variable, EXITS};

use tairix_abi::time::Time64;
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::boot;
use tairix_riscos_kernel::os::{Ended, Fail, Os, Outcome, Unwind};

/// The own disc's folder and the disc's name.
const HOME: (&str, &str) = ("/home", "Home");
const BOOT_DIR: &str = "/home/!Boot";
const PRE_DESK: &str = "/home/!Boot/Choices/Boot/PreDesk";

/// `name`'s value, as text.
fn value(os: &mut Os<'_>, name: &[u8]) -> Option<String> {
    variable(os, name).map(|value| String::from_utf8_lossy(&value).into_owned())
}

/// An own disc holding a boot application with an empty `PreDesk`.
fn booted_disc() -> Tree {
    Tree::new().dir(PRE_DESK)
}

#[test]
fn a_disc_with_no_boot_application_is_given_one_and_the_boot_variables() {
    let tree = Tree::new().dir("/home");
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    let report = boot::start(&mut os).expect("booted");
    assert_eq!(report.failures, []);
    assert_eq!(tree.names(BOOT_DIR), ["Choices", "Library", "Resources"]);
    assert_eq!(tree.names("/home/!Boot/Choices"), ["Boot"]);
    assert_eq!(tree.names("/home/!Boot/Choices/Boot"), ["PreDesk", "Tasks"]);
    for (name, expected) in [
        (&b"Boot$Dir"[..], "HostFS::Home.$.!Boot"),
        (b"Boot$Path", "HostFS::Home.$.!Boot."),
        (b"Boot$OSVersion", "530"),
        (b"Boot$State", "desktop"),
        (b"Boot$Unique", "Local"),
        (b"Boot$ToBeLoaded", "Boot:Choices.Boot.PreDesk"),
        (b"Boot$ToBeTasks", "Boot:Choices.Boot.Tasks"),
        (b"Choices$Dir", "HostFS::Home.$.!Boot.Choices"),
        (b"Choices$Write", "HostFS::Home.$.!Boot.Choices"),
        (b"Choices$Path", "HostFS::Home.$.!Boot.Choices."),
        (b"System$Dir", "Resources:$.Resources.System"),
        (b"System$Path", "Resources:$.Resources.System."),
    ] {
        assert_eq!(
            value(&mut os, name).as_deref(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(name)
        );
    }
    let run_path = value(&mut os, b"Run$Path").unwrap_or_default();
    assert!(run_path.ends_with(",Boot:Library."), "{run_path}");
}

#[test]
fn a_boot_application_the_disc_has_is_kept_as_it_is() {
    let tree = Tree::new()
        .dir(BOOT_DIR)
        .file("/home/!Boot/Mine,fff", b"kept");
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    assert_eq!(boot::start(&mut os).expect("booted").failures, []);
    assert_eq!(tree.names(BOOT_DIR), ["Mine,fff"], "nothing made beside it");
    assert_eq!(
        tree.bytes("/home/!Boot/Mine,fff").as_deref(),
        Some(&b"kept"[..])
    );
    assert_eq!(
        value(&mut os, b"Boot$Dir").as_deref(),
        Some("HostFS::Home.$.!Boot")
    );
}

/// A boot application a TAIRiX program made, with no RISC OS words and times
/// finer than a stamp holds, is the disc's own: nothing is made beside it,
/// and what its `PreDesk` holds still runs.
#[test]
fn a_boot_application_timed_finer_than_a_stamp_is_still_the_discs() {
    let made = Time64::new(1_765_000_000, 123_456_789).expect("a time");
    let run = "/home/!Boot/Choices/Boot/PreDesk/A,feb";
    let mut tree = booted_disc().file(run, b"Set Probe$Log ran\n");
    for path in [
        BOOT_DIR,
        "/home/!Boot/Choices",
        "/home/!Boot/Choices/Boot",
        PRE_DESK,
        run,
    ] {
        tree = tree.stamped(path, made, made);
    }
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    assert_eq!(boot::start(&mut os).expect("booted").failures, []);
    assert_eq!(tree.names(BOOT_DIR), ["Choices"], "nothing made beside it");
    assert_eq!(value(&mut os, b"Probe$Log").as_deref(), Some("ran"));
}

#[test]
fn pre_desktop_is_obeyed_then_pre_desk_run_files_before_directories() {
    let tree = booted_disc()
        .file(
            "/home/!Boot/Choices/Boot/PreDesktop,feb",
            b"Set Probe$Log <Probe$Log>D\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"Set Probe$Log <Probe$Log>B\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/C,feb",
            b"Set Probe$Log <Probe$Log>C\n",
        )
        .dir("/home/!Boot/Choices/Boot/PreDesk/!App")
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/!App/!Run,feb",
            b"Set Probe$Log <Probe$Log>R\n",
        )
        .dir("/home/!Boot/Choices/Boot/PreDesk/NoRun");
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    assert_eq!(boot::start(&mut os).expect("booted").failures, []);
    assert_eq!(value(&mut os, b"Probe$Log").as_deref(), Some("DBCR"));
}

#[test]
fn each_failure_is_kept_and_the_boot_goes_on() {
    let tree = booted_disc()
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/A,feb",
            b"Set Probe$Log <Probe$Log>a\nNoSuchCommandAnywhere\nSet Probe$Log <Probe$Log>x\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"Set Probe$Log <Probe$Log>b\n",
        );
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    let report = boot::start(&mut os).expect("booted");
    assert_eq!(
        value(&mut os, b"Probe$Log").as_deref(),
        Some("ab"),
        "the failing file ended there"
    );
    let [failure] = report.failures.as_slice() else {
        panic!("one failure: {:?}", report.failures);
    };
    assert_eq!(failure.line, b"Obey -c Boot:Choices.Boot.PreDesk.A");
    assert_ne!(failure.number, 0);
    assert!(!failure.text.is_empty());
}

#[test]
fn the_desktop_half_boots_each_resource_application_then_runs_each_task() {
    let tree = booted_disc()
        .file(
            &format!("{PRE_DESK}/State,feb"),
            b"Set Probe$State <Boot$State>\n",
        )
        .file(
            "/home/!Boot/Resources/!Zed/!Boot,feb",
            b"Set Probe$Booted <Probe$Booted>Z\n",
        )
        .file(
            "/home/!Boot/Resources/!Alpha/!Boot,feb",
            b"Set Probe$Booted <Probe$Booted>A\n",
        )
        .file(
            "/home/!Boot/Resources/NotAnApp/!Boot,feb",
            b"Set Probe$Booted <Probe$Booted>N\n",
        )
        .file("/home/!Boot/Resources/!File,fff", b"")
        .file("/home/!Boot/Choices/Boot/Tasks/Clock,ffb", b"")
        .dir("/home/!Boot/Choices/Boot/Tasks/!Edit");
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    let report = boot::start(&mut os).expect("booted");
    assert_eq!(
        value(&mut os, b"Probe$State").as_deref(),
        Some("commands"),
        "PreDesk's half"
    );
    assert_eq!(value(&mut os, b"Boot$State").as_deref(), Some("desktop"));
    assert_eq!(
        value(&mut os, b"Probe$Booted").as_deref(),
        Some("AZ"),
        "applications alone booted, in their directory's order"
    );
    // No Window Manager is here, so each task's start fails, and is kept as
    // it was.
    let lines: Vec<String> = report
        .failures
        .iter()
        .map(|failure| String::from_utf8_lossy(&failure.line).into_owned())
        .collect();
    assert_eq!(
        lines,
        [
            "Filer_Run Boot:Choices.Boot.Tasks.!Edit",
            "Filer_Run Boot:Choices.Boot.Tasks.Clock",
        ],
        "each task in its directory's order"
    );
}

#[test]
fn a_report_keeps_the_first_failures_and_counts_the_rest() {
    let mut tree = booted_disc();
    for n in 0..70 {
        tree = tree.file(
            &format!("{PRE_DESK}/F{n:02},feb"),
            b"NoSuchCommandAnywhere\n",
        );
    }
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    let report = boot::start(&mut os).expect("booted");
    assert_eq!(report.failures.len(), 64);
    assert_eq!(report.omitted, 6);
    assert_eq!(
        report.failures[0].line, b"Obey -c Boot:Choices.Boot.PreDesk.F00",
        "in the order met"
    );
}

#[test]
fn a_boot_file_is_run_in_place_of_a_boot_application() {
    let tree = Tree::new().file("/home/!Boot,feb", b"Set Probe$Ran 1\n");
    let mut session = session_with(&tree, Some(HOME), &[]);
    let mut os = session.kernel.os();
    assert_eq!(boot::start(&mut os).expect("booted").failures, []);
    assert_eq!(value(&mut os, b"Probe$Ran").as_deref(), Some("1"));
    assert_eq!(
        tree.names("/home"),
        ["!Boot,feb"],
        "no boot application made beside it"
    );
    assert_eq!(value(&mut os, b"Boot$Dir"), None);
}

#[test]
fn a_session_with_no_disc_of_its_own_boots_nothing_and_keeps_choices_in_memory() {
    let tree = Tree::new().dir("/apps");
    let mut session = session(&tree, &[("/apps", "Apps", false)]);
    let mut os = session.kernel.os();
    assert_eq!(boot::start(&mut os).expect("started").failures, []);
    assert_eq!(
        value(&mut os, b"Choices$Write").as_deref(),
        Some("HostFS::Choices.$")
    );
    assert_eq!(
        value(&mut os, b"Choices$Path").as_deref(),
        Some("HostFS::Choices.$.")
    );
    assert_eq!(value(&mut os, b"Boot$Dir"), None);
    assert_eq!(
        value(&mut os, b"System$Path").as_deref(),
        Some("Resources:$.Resources.System."),
        "set, as programs insist"
    );
    assert_eq!(tree.names("/apps"), Vec::<String>::new());
}

#[test]
fn a_file_the_boot_obeys_that_fails_once_its_program_exits_is_kept_and_the_boot_goes_on() {
    let tree = booted_disc()
        .file("/home/!Boot/Abs,ff8", &EXITS)
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/A,feb",
            b"Run Boot:Abs\nNoSuchCommandAnywhere\nSet Probe$Log <Probe$Log>x\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"Set Probe$Log <Probe$Log>b\n",
        );
    let mut session = session_with(&tree, Some(HOME), &[]);
    common::session(&mut session.kernel, 0x1_0000);
    let mut os = session.kernel.os();
    let refused = unknown_command(&mut os);
    let started = boot::start(&mut os);
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(
        run_out(&mut session.kernel),
        Outcome::Ended(Ended::Exit { code: 0 }),
        "the boot went on to its end"
    );
    let mut os = session.kernel.os();
    assert_eq!(
        value(&mut os, b"Probe$Log").as_deref(),
        Some("b"),
        "A ended at its failure, then B ran"
    );
    let report = boot::reported(&mut os);
    let [failure] = report.failures.as_slice() else {
        panic!("one failure: {:?}", report.failures);
    };
    assert_eq!(
        (failure.line.as_slice(), failure.number),
        (&b"Obey -c Boot:Choices.Boot.PreDesk.A"[..], refused),
        "the boot's line that ran the file, with the file's error"
    );
}

/// The number of the error the boot's sessions give a command no module or
/// file provides.
fn unknown_command(os: &mut Os<'_>) -> u32 {
    match command(os, b"NoSuchCommandAnywhere") {
        Err(Fail::Error(block)) => os.read_word(block).expect("its number"),
        other => panic!("refused, not {other:?}"),
    }
}

/// A file a boot file obeys once a program it ran has exited, which fails
/// once a program it runs exits in turn: its failure is the line of the
/// boot file that obeyed it, then the boot's line that obeyed that.
#[test]
fn a_failure_handed_up_through_two_files_is_kept_by_the_boot_at_its_own_line() {
    let tree = booted_disc()
        .file("/home/!Boot/Abs,ff8", &EXITS)
        .file(
            "/home/!Boot/Inner,feb",
            b"Run Boot:Abs\nNoSuchCommandAnywhere\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/A,feb",
            b"Run Boot:Abs\nObey Boot:Inner\nSet Probe$Log <Probe$Log>a\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"Set Probe$Log <Probe$Log>b\n",
        );
    let mut session = session_with(&tree, Some(HOME), &[]);
    common::session(&mut session.kernel, 0x1_0000);
    let mut os = session.kernel.os();
    let refused = unknown_command(&mut os);
    assert!(matches!(
        boot::start(&mut os),
        Err(Fail::Unwind(Unwind::Transfer))
    ));
    assert_eq!(
        run_out(&mut session.kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = session.kernel.os();
    assert_eq!(value(&mut os, b"Probe$Log").as_deref(), Some("b"));
    let report = boot::reported(&mut os);
    let [failure] = report.failures.as_slice() else {
        panic!("one failure: {:?}", report.failures);
    };
    assert_eq!(
        (failure.line.as_slice(), failure.number),
        (&b"Obey -c Boot:Choices.Boot.PreDesk.A"[..], refused)
    );
}

/// `*Repeat` is a program: a walk it runs that fails ends it, and with it
/// the boot that started it, as any program that fails does.
#[test]
fn a_walk_a_boot_file_started_that_fails_ends_the_boot() {
    let tree = booted_disc()
        .file("/home/!Boot/P/A1,ff8", &EXITS)
        .file("/home/!Boot/P/A2,feb", b"NoSuchCommandAnywhere\n")
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/A,feb",
            b"Repeat Run Boot:P\nSet Probe$Log <Probe$Log>a\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"Set Probe$Log <Probe$Log>b\n",
        );
    let mut session = session_with(&tree, Some(HOME), &[]);
    common::session(&mut session.kernel, 0x1_0000);
    let mut os = session.kernel.os();
    let refused = unknown_command(&mut os);
    assert!(matches!(
        boot::start(&mut os),
        Err(Fail::Unwind(Unwind::Transfer))
    ));
    let ended = run_out(&mut session.kernel);
    assert!(
        matches!(ended, Outcome::Ended(Ended::Error { number, .. }) if number == refused),
        "the walk's error: {ended:?}"
    );
    assert_eq!(value(&mut session.kernel.os(), b"Probe$Log"), None);
}

#[test]
fn the_boot_goes_on_once_a_program_it_started_exits() {
    let tree = booted_disc()
        .file("/home/!Boot/Choices/Boot/PreDesk/A,ff8", &EXITS)
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/B,feb",
            b"NoSuchCommandAnywhere\n",
        )
        .file(
            "/home/!Boot/Choices/Boot/PreDesk/C,feb",
            b"Set Probe$After 1\n",
        );
    let mut session = session_with(&tree, Some(HOME), &[]);
    common::session(&mut session.kernel, 0x1_0000);
    let mut os = session.kernel.os();
    let started = boot::start(&mut os);
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(
        value(&mut os, b"Probe$After"),
        None,
        "not yet: the program runs first"
    );
    assert_eq!(
        run_out(&mut session.kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = session.kernel.os();
    assert_eq!(value(&mut os, b"Probe$After").as_deref(), Some("1"));
    let report = boot::reported(&mut os);
    let [failure] = report.failures.as_slice() else {
        panic!("one failure: {:?}", report.failures);
    };
    assert_eq!(failure.line, b"Obey -c Boot:Choices.Boot.PreDesk.B");
    assert_eq!(
        boot::reported(&mut os),
        boot::Report::default(),
        "taken once"
    );
}
