//! `*Run` where the corpus cannot follow: a file run as the application,
//! which leaves the call, and one that cannot be loaded where it must run;
//! and scripts going on once a program one of their lines started exits.

mod common;

use common::{call, command, read, run_out, save, session, text, variable, EXITS, FAILS};
use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::filing::fs::stamp;
use tairix_riscos_kernel::memory::layout::{APPLICATION, SHARED};
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::os::{Ended, Fail, Os, Outcome, Regs, Unwind};
use tairix_riscos_kernel::release::{Era, RISC_PC};
use tairix_riscos_kernel::swi::os::{fs_control, CHANGE_REDIRECTION, FILE, FIND, FS_CONTROL};
use tairix_riscos_kernel::swi::X;
use tairix_riscos_kernel::Choices;

/// `OS_FSControl` 4 on `name`, as it comes back.
fn run(os: &mut Os<'_>, name: &[u8]) -> Result<(), Fail> {
    let name = text(os, name);
    let mut regs = Regs::default();
    regs.r[..2].copy_from_slice(&[fs_control::RUN, name]);
    os.perform(X | FS_CONTROL, &mut regs)
}

/// The error number `outcome` refused with.
fn refusal(os: &mut Os<'_>, outcome: Result<(), Fail>) -> u32 {
    match outcome {
        Err(Fail::Error(block)) => os.read_word(block).expect("its number"),
        other => panic!("refused, not {other:?}"),
    }
}

/// `name` given untyped load and execution addresses.
fn untyped(os: &mut Os<'_>, name: &[u8], load: u32, exec: u32) {
    let name = text(os, name);
    call(os, FILE, &[1, name, load, exec, 0, 0x03]).expect("addresses kept");
}

/// FileSwitch starts with the paths a program to run and a file to read
/// are looked for along, as genuine RISC OS 5.30 was probed starting with
/// them: the current directory then the library, and the name alone.
#[test]
fn fileswitch_starts_with_the_run_and_file_paths() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    assert_eq!(variable(&mut os, b"Run$Path").as_deref(), Some(&b",%."[..]));
    assert_eq!(variable(&mut os, b"File$Path").as_deref(), Some(&b""[..]));
}

#[test]
fn an_absolute_file_is_loaded_into_application_space_and_entered() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let code = [0x11, 0x00, 0x00, 0xEF, 0x0E, 0xF0, 0xA0, 0xE1];
    save(&mut os, b"RAM:$.App", 0xFF8, &code).expect("saved");
    let outcome = run(&mut os, b"RAM:$.App");
    assert!(
        matches!(outcome, Err(Fail::Unwind(Unwind::Transfer))),
        "left for the application, not {outcome:?}"
    );
    assert_eq!(read(&mut os, 0x8000, code.len()), code, "loaded at &8000");
}

/// An Absolute that stores its CPSR at `&8038` and exits: an AIF header of
/// address mode `mode` where `header`, else the same code with no header.
fn reporting(mode: u32, header: bool) -> Vec<u8> {
    let mut words = [0_u32; 16];
    // MRS R0, CPSR; STR R0, [PC, #&2C], which is &8038.
    words[..2].copy_from_slice(&[0xE10F_0000, 0xE58F_002C]);
    let exit = if header { 4 } else { 3 };
    words[2..exit].fill(0xE1A0_0000);
    words[exit] = 0xEF00_0011;
    words[12] = mode;
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The profile `image`, run as an Absolute in the shared session's layout
/// after `chosen` is chosen for its context, ran on, as its mode said, and
/// the profile its slot was made.
fn ran_on(image: &[u8], chosen: Option<Bits>) -> (Bits, Option<Bits>) {
    let mut kernel = common::kernel_shared();
    common::session_of(&mut kernel, 0x1_0000, Bits::Bit26);
    let mut os = kernel.os();
    os.choose(Choices {
        profile: chosen,
        ..Choices::NONE
    });
    save(&mut os, b"RAM:$.App", 0xFF8, image).expect("saved");
    let outcome = run(&mut os, b"RAM:$.App");
    assert!(
        matches!(outcome, Err(Fail::Unwind(Unwind::Transfer))),
        "{outcome:?}"
    );
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    let cpsr = os.read_word(0x8038).expect("its report");
    let bits = if cpsr & 0x10 == 0 {
        Bits::Bit26
    } else {
        Bits::Bit32
    };
    let memory = kernel.memory();
    let slot = memory.current_slot().expect("its slot");
    (bits, memory.slot_bits(slot))
}

#[test]
fn an_absolute_runs_on_the_profile_its_aif_header_declares() {
    for (image, bits, why) in [
        (reporting(32, true), Bits::Bit32, "declared 32-bit"),
        (reporting(0x120, true), Bits::Bit32, "flags above the mode"),
        (reporting(26, true), Bits::Bit26, "declared 26-bit"),
        (reporting(0, true), Bits::Bit26, "made before the field was"),
        (
            reporting(32, false),
            Bits::Bit26,
            "no header declares nothing",
        ),
    ] {
        assert_eq!(ran_on(&image, None), (bits, Some(bits)), "{why}");
    }
}

#[test]
fn the_profile_chosen_for_a_context_is_what_its_programs_run_on() {
    assert_eq!(
        ran_on(&reporting(32, false), Some(Bits::Bit32)),
        (Bits::Bit32, Some(Bits::Bit32)),
        "an image that declares nothing, run 32-bit"
    );
    assert_eq!(
        ran_on(&reporting(32, true), Some(Bits::Bit26)),
        (Bits::Bit26, Some(Bits::Bit26)),
        "one that declares 32-bit, run 26-bit"
    );
}

/// An Absolute saved as `name`, made at five-byte time `made`; nought leaves
/// it undated.
fn made_at(os: &mut Os<'_>, name: &[u8], made: u64) {
    save(os, name, 0xFF8, &0xEF00_0011_u32.to_le_bytes()).expect("saved");
    let [a, b, c, d, high, ..] = made.to_le_bytes();
    let load = stamp::typed(0xFF8, high.into());
    let name = text(os, name);
    let exec = u32::from_le_bytes([a, b, c, d]);
    call(os, FILE, &[1, name, load, exec, 0, 0x03]).expect("dated");
}

/// The depth a context sees the desktop at, and what its software is taken to
/// be made for, once it has run each of `runs`, among `files` each made when
/// it says, after `chosen` was chosen for it.
fn after(files: &[(&[u8], u64)], runs: &[&[u8]], chosen: Option<Depth>) -> (Depth, Option<Era>) {
    let mut kernel = common::kernel_shared();
    common::session_of(&mut kernel, 0x1_0000, Bits::Bit26);
    let mut os = kernel.os();
    os.choose(Choices {
        depth: chosen,
        ..Choices::NONE
    });
    let directory = text(&mut os, b"RAM:$.!App");
    call(&mut os, FILE, &[8, directory, 0, 0, 0]).expect("made");
    for &(name, made) in files {
        made_at(&mut os, name, made);
    }
    for name in runs {
        let outcome = run(&mut os, name);
        assert!(
            matches!(outcome, Err(Fail::Unwind(Unwind::Transfer))),
            "{outcome:?}"
        );
    }
    (os.desktop_depth(), os.era())
}

/// As [`after`], the depth alone.
fn desktop_after(files: &[(&[u8], u64)], runs: &[&[u8]], chosen: Option<Depth>) -> Depth {
    after(files, runs, chosen).0
}

const RUN_FILE: &[u8] = b"RAM:$.!App.!Run";
const RUN_IMAGE: &[u8] = b"RAM:$.!App.!RunImage";
const OLD: u64 = RISC_PC - 1;

#[test]
fn a_program_from_before_risc_os_3_5_sees_a_desktop_of_sixteen_colours() {
    const FILE: &[u8] = b"RAM:$.Prog";
    for (made, depth) in [
        (OLD, Depth::Bits4),
        (RISC_PC, Depth::Bits32),
        (0, Depth::Bits32),
    ] {
        let seen = desktop_after(&[(FILE, made)], &[FILE], None);
        assert_eq!(seen, depth, "made at {made:#X}");
    }
}

#[test]
fn an_application_is_as_new_as_the_newer_of_its_run_file_and_its_image() {
    for (run, image, depth) in [
        (OLD, Some(OLD), Depth::Bits4),
        (OLD, None, Depth::Bits4),
        (OLD, Some(RISC_PC), Depth::Bits32),
        (RISC_PC, Some(OLD), Depth::Bits32),
        (0, Some(OLD), Depth::Bits4),
    ] {
        let mut files = vec![(RUN_FILE, run)];
        files.extend(image.map(|made| (RUN_IMAGE, made)));
        // Named as the desktop runs one, and as a program does.
        for name in [RUN_FILE, b"RAM:$.!App"] {
            let seen = desktop_after(&files, &[name], None);
            assert_eq!(seen, depth, "{run:#X} and {image:X?}");
        }
    }
}

#[test]
fn the_first_program_a_context_runs_settles_its_age_and_its_desktop_unless_the_user_chose() {
    const NEW: &[u8] = b"RAM:$.New";
    let files = [(RUN_FILE, OLD), (NEW, RISC_PC)];
    assert_eq!(
        after(&files, &[RUN_FILE, NEW], None),
        (Depth::Bits4, Some(Era::Archimedes)),
        "what it goes on to run changes nothing"
    );
    assert_eq!(
        after(&files, &[NEW, RUN_FILE], None),
        (Depth::Bits32, Some(Era::Later))
    );
    for chosen in Depth::ALL {
        for name in [RUN_FILE, NEW] {
            assert_eq!(desktop_after(&files, &[name], Some(chosen)), chosen);
        }
    }
}

#[test]
fn a_26_bit_program_is_refused_a_slot_past_a_26_bit_slot_s_top() {
    let mut kernel = common::kernel_shared();
    let bytes = SHARED.top_26bit + 0x1000 - APPLICATION;
    common::session_of(&mut kernel, bytes, Bits::Bit32);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.App", 0xFF8, &reporting(26, true)).expect("saved");
    let outcome = run(&mut os, b"RAM:$.App");
    assert_eq!(refusal(&mut os, outcome), 0x400);
}

#[test]
fn a_file_that_cannot_be_loaded_where_it_runs_is_refused() {
    let mut kernel = common::kernel();
    let limit = session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.High", 0xFFD, &[0; 64]).expect("saved");
    untyped(&mut os, b"RAM:$.High", limit - 16, limit - 16);
    let outcome = run(&mut os, b"RAM:$.High");
    assert_eq!(refusal(&mut os, outcome), 0x400, "past the memory limit");
    save(&mut os, b"RAM:$.Low", 0xFFD, &[0; 64]).expect("saved");
    untyped(&mut os, b"RAM:$.Low", 0x4000, 0x4000);
    let outcome = run(&mut os, b"RAM:$.Low");
    assert_eq!(refusal(&mut os, outcome), 0x400, "below application space");
}

#[test]
fn an_untyped_file_runs_from_its_own_addresses() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let code = [0xE1, 0xA0, 0x00, 0x00, 0x11, 0x00, 0x00, 0xEF];
    save(&mut os, b"RAM:$.Own", 0xFFD, &code).expect("saved");
    untyped(&mut os, b"RAM:$.Own", 0x9000, 0x9004);
    let outcome = run(&mut os, b"RAM:$.Own");
    assert!(
        matches!(outcome, Err(Fail::Unwind(Unwind::Transfer))),
        "{outcome:?}"
    );
    assert_eq!(
        read(&mut os, 0x9000, code.len()),
        code,
        "loaded at its load address"
    );
}

#[test]
fn an_obey_file_goes_on_once_a_program_it_ran_exits() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.O",
        0xFEB,
        b"Set Probe$A 1\nRun RAM:$.Abs\nSet Probe$B 2\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.O");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(variable(&mut os, b"Probe$A").as_deref(), Some(&b"1"[..]));
    assert_eq!(
        variable(&mut os, b"Probe$B"),
        None,
        "not yet: the program runs first"
    );
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    assert_eq!(variable(&mut os, b"Probe$B").as_deref(), Some(&b"2"[..]));
}

#[test]
fn a_context_s_scripts_are_its_own_and_close_with_it() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.A",
        0xFEB,
        b"Run RAM:$.Abs\nSet Probe$A on\n",
    )
    .expect("saved");
    save(
        &mut os,
        b"RAM:$.B",
        0xFEB,
        b"Run RAM:$.Abs\nSet Probe$B on\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.A");
    assert!(matches!(started, Err(Fail::Unwind(Unwind::Transfer))));
    let first = os.context();
    os.launch_context().expect("launched");
    tairix_riscos_filing::session::application_slot(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let started = command(&mut os, b"Obey RAM:$.B");
    assert!(matches!(started, Err(Fail::Unwind(Unwind::Transfer))));
    assert!(
        command(&mut os, b"Delete RAM:$.B").is_err(),
        "its Obey file open while its script waits"
    );
    os.end_context(first).expect("ended");
    let mut os = kernel.os();
    command(&mut os, b"Delete RAM:$.B").expect("closed as its context ended");
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    assert_eq!(
        variable(&mut os, b"Probe$A").as_deref(),
        Some(&b"on"[..]),
        "the first context's script went on, whatever the second began"
    );
    assert_eq!(variable(&mut os, b"Probe$B"), None);
}

#[test]
fn a_context_s_spool_exec_and_redirection_files_close_with_it() {
    const HELD: [&[u8]; 3] = [
        b"Delete RAM:$.Spooled",
        b"Delete RAM:$.In",
        b"Delete RAM:$.Redirected",
    ];
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.In", 0xFFF, b"PRINT\r").expect("saved");
    let first = os.context();
    os.launch_context().expect("launched");
    tairix_riscos_filing::session::application_slot(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    command(&mut os, b"Spool RAM:$.Spooled").expect("spooling");
    command(&mut os, b"Exec RAM:$.In").expect("its input to come from the file");
    let name = text(&mut os, b"RAM:$.Redirected");
    let handle = call(&mut os, FIND, &[0x80, name]).expect("opened").r[0];
    call(&mut os, CHANGE_REDIRECTION, &[0x100, handle]).expect("redirected");
    for delete in HELD {
        assert!(
            command(&mut os, delete).is_err(),
            "held open while its context runs"
        );
    }
    os.end_context(first).expect("ended");
    let mut os = kernel.os();
    for delete in HELD {
        command(&mut os, delete).expect("closed as its context ended");
    }
}

#[test]
fn nested_obey_files_go_on_innermost_first() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.Inner",
        0xFEB,
        b"Run RAM:$.Abs\nSet Probe$Log <Probe$Log>i\n",
    )
    .expect("saved");
    save(
        &mut os,
        b"RAM:$.Outer",
        0xFEB,
        b"Set Probe$Log o\nObey RAM:$.Inner\nSet Probe$Log <Probe$Log>o\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.Outer");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    assert_eq!(
        variable(&mut os, b"Probe$Log").as_deref(),
        Some(&b"oio"[..])
    );
}

/// The number of the error `line` gives run on its own.
fn refused_line(os: &mut Os<'_>, line: &[u8]) -> u32 {
    let outcome = command(os, line);
    refusal(os, outcome)
}

#[test]
fn a_line_that_fails_once_its_obey_file_goes_on_ends_it_with_that_error() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let refused = refused_line(&mut os, b"NoSuchCommandAnywhere");
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.O",
        0xFEB,
        b"Run RAM:$.Abs\nNoSuchCommandAnywhere\nSet Probe$After 1\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.O");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    let ended = run_out(&mut kernel);
    assert!(
        matches!(ended, Outcome::Ended(Ended::Error { number, .. }) if number == refused),
        "the line's own error: {ended:?}"
    );
    assert_eq!(variable(&mut kernel.os(), b"Probe$After"), None);
}

#[test]
fn a_nested_obey_file_that_fails_once_it_goes_on_fails_the_line_that_ran_it() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let refused = refused_line(&mut os, b"NoSuchCommandAnywhere");
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.Inner",
        0xFEB,
        b"Run RAM:$.Abs\nNoSuchCommandAnywhere\n",
    )
    .expect("saved");
    save(
        &mut os,
        b"RAM:$.Outer",
        0xFEB,
        b"Obey RAM:$.Inner\nSet Probe$Outer 1\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.Outer");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    let ended = run_out(&mut kernel);
    assert!(
        matches!(ended, Outcome::Ended(Ended::Error { number, .. }) if number == refused),
        "the inner file's error, ending the outer: {ended:?}"
    );
    assert_eq!(variable(&mut kernel.os(), b"Probe$Outer"), None);
}

/// `Filer_Action` begun with no Window Manager to give it its slot: its
/// start fails, and ends the program, as nothing called it.
#[test]
fn a_module_whose_start_fails_ends_the_program_with_that_error() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let mut slot = Regs::default();
    slot.r[..2].copy_from_slice(&[0x10_0000, u32::MAX]);
    let asked = os.perform(X | tairix_riscos_kernel::swi::wimp::SLOT_SIZE, &mut slot);
    let refused = refusal(&mut os, asked);
    let started = command(&mut os, b"Filer_Action");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    let ended = run_out(&mut kernel);
    assert!(
        matches!(ended, Outcome::Ended(Ended::Error { number, .. }) if number == refused),
        "its start's error: {ended:?}"
    );
}

#[test]
fn a_program_that_fails_ends_the_scripts_it_was_started_from() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    save(&mut os, b"RAM:$.Fails", 0xFF8, &FAILS).expect("saved");
    save(&mut os, b"RAM:$.Abs", 0xFF8, &EXITS).expect("saved");
    save(
        &mut os,
        b"RAM:$.O",
        0xFEB,
        b"Run RAM:$.Fails\nSet Probe$After 1\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.O");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert!(matches!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Error {
            number: 0x12345,
            ..
        })
    ));
    let mut os = kernel.os();
    assert_eq!(
        variable(&mut os, b"Probe$After"),
        None,
        "the failure ended the file"
    );
    save(
        &mut os,
        b"RAM:$.P",
        0xFEB,
        b"Run RAM:$.Abs\nSet Probe$Later 1\n",
    )
    .expect("saved");
    let started = command(&mut os, b"Obey RAM:$.P");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    assert_eq!(
        variable(&mut os, b"Probe$Later").as_deref(),
        Some(&b"1"[..])
    );
    assert_eq!(
        variable(&mut os, b"Probe$After"),
        None,
        "the ended file never went on"
    );
    command(&mut os, b"Delete RAM:$.O").expect("the ended file let go");
}

/// An Absolute that installs an exit handler of its own, obeys `RAM:$.B`,
/// puts the handler it replaced back, then exits.
const OBEYS_UNDER_ITS_OWN_EXIT_HANDLER: [u32; 23] = [
    0xE3A0_000B, // MOV r0, #11
    0xE28F_103C, // ADR r1, its handler
    0xE3A0_2000,
    0xE3A0_3000,
    0xEF02_0040, // XOS_ChangeEnvironment
    0xE28F_4034, // ADR r4, saved
    0xE884_000E, // STMIA r4, {r1-r3}
    0xE28F_0038, // ADR r0, the command
    0xEF02_0005, // XOS_CLI
    0xE3A0_000B,
    0xE28F_4020, // ADR r4, saved
    0xE894_000E, // LDMIA r4, {r1-r3}
    0xEF02_0040,
    0xE3A0_0000,
    0xE3A0_1000,
    0xE3A0_2000,
    0xEF00_0011, // OS_Exit
    0xE1A0_0000,
    0xEF00_0011, // its handler
    0xE1A0_0000,
    0,
    0,
    0,
];

#[test]
fn a_file_a_program_obeys_under_its_own_exit_handler_leaves_the_file_that_ran_it_waiting() {
    let mut kernel = common::kernel();
    session(&mut kernel, 0x1_0000);
    let mut os = kernel.os();
    let mut program: Vec<u8> = OBEYS_UNDER_ITS_OWN_EXIT_HANDLER
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    program.extend_from_slice(b"Obey RAM:$.B\0");
    save(&mut os, b"RAM:$.P", 0xFF8, &program).expect("saved");
    save(&mut os, b"RAM:$.B", 0xFEB, b"Set Probe$B 1\n").expect("saved");
    save(&mut os, b"RAM:$.A", 0xFEB, b"Run RAM:$.P\nSet Probe$A 1\n").expect("saved");
    let started = command(&mut os, b"Obey RAM:$.A");
    assert!(
        matches!(started, Err(Fail::Unwind(Unwind::Transfer))),
        "{started:?}"
    );
    assert_eq!(
        run_out(&mut kernel),
        Outcome::Ended(Ended::Exit { code: 0 })
    );
    let mut os = kernel.os();
    assert_eq!(variable(&mut os, b"Probe$B").as_deref(), Some(&b"1"[..]));
    assert_eq!(
        variable(&mut os, b"Probe$A").as_deref(),
        Some(&b"1"[..]),
        "the file that ran the program went on once it exited"
    );
}
