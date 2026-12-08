//! The Window Manager in a session with FileSwitch and the VDU drivers, held
//! to what genuine RISC OS 5.30 was probed answering outside the desktop, and
//! its sprite pools in every kind of session.

mod common;

use common::{drained_with, refusal, swi, wimp_session, BLOCK, MODULES, NULLS_MASKED};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{
    command, machine_session, session, shared_session, Session, Setup, DISC, SLOT_BYTES,
};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::FREE_POOL;
use tairix_riscos_kernel::os::Fail;
use tairix_riscos_kernel::swi::os::{
    BYTE, CHANGE_ENVIRONMENT, GET_ENV, READ_DYNAMIC_AREA, READ_PALETTE, WRITE_C,
};
use tairix_riscos_kernel::swi::{chunk, wimp};

/// The slot the next application is given until one is set.
const FIRST_NEXT: u32 = 0x10_0000;
/// `OS_Byte` 106, the pointer's shape and whether it follows the mouse.
const POINTER: u32 = tairix_riscos_kernel::byte::SELECT_POINTER as u32;
/// `OS_Byte` 106's bit for a pointer left where it is.
const UNLINKED: u32 = tairix_riscos_kernel::byte::POINTER_UNLINKED as u32;
/// `OS_ReadPalette`'s kind for the pointer's colours.
const POINTER_COLOUR: u32 = tairix_vdu::palette::kind::POINTER as u32;
/// The refusal `*Pointer` gives a parameter it does not take.
const BAD_POINTER: (u32, &str) = (0x28B, "*Pointer turns the pointer off with 0 and on with 1");

/// The kinds of session: RISC OS 5's layout, the shared one 26-bit programs
/// run in, and machine mode's Archimedes; each with a disc of `files`.
#[derive(Clone, Copy, Debug)]
enum Kind {
    RiscOs5,
    Shared,
    Archimedes,
}

fn with_files(kind: Kind, files: &[(&str, Vec<u8>)]) -> Session {
    let mut tree = Tree::new().dir(DISC);
    for (name, bytes) in files {
        tree = tree.file(&format!("{DISC}/{name},ff9"), bytes);
    }
    let setup = Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: &MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: Some(&tree),
    };
    match kind {
        Kind::RiscOs5 => session(&setup),
        Kind::Shared => shared_session(
            &setup,
            tairix_riscos_machine::chips(None).expect("their absence"),
        ),
        Kind::Archimedes => machine_session(
            &setup,
            Machine::Archimedes,
            tairix_riscos_machine::chips(Some(Machine::Archimedes)).expect("its chips"),
        ),
    }
}

/// A sprite file of `count` sprites of one word by one row in mode 12, each
/// named `prefix` and its number.
fn sprite_file(prefix: &str, count: u32) -> Vec<u8> {
    let next = 48u32;
    let mut file = Vec::new();
    for word in [count, 16, 16 + next * count] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    for n in 0..count {
        file.extend_from_slice(&next.to_le_bytes());
        let mut name = [0u8; 12];
        let text = format!("{prefix}{n}");
        name[..text.len()].copy_from_slice(text.as_bytes());
        file.extend_from_slice(&name);
        for word in [0u32, 0, 0, 31, 44, 44, 12, n] {
            file.extend_from_slice(&word.to_le_bytes());
        }
    }
    file
}

/// Whether `Wimp_SpriteOp` finds a sprite of `name` in the pools.
fn pooled(s: &mut Session, name: &str) -> bool {
    let at = APPLICATION + 0x7000;
    {
        let mut os = s.kernel.os();
        os.write_bytes(at, name.as_bytes()).expect("the name");
        os.write_byte(at + u32::try_from(name.len()).expect("short"), 0)
            .expect("its end");
    }
    swi(s, wimp::SPRITE_OP, &[24, 0, at]).is_ok()
}

/// The RAM pool's area and its words: size, count, first and free.
fn ram_pool(s: &mut Session) -> (u32, [u32; 4]) {
    let area = swi(s, wimp::BASE_OF_SPRITES, &[]).expect("the pools").r[1];
    let mut words = [0; 4];
    s.kernel
        .os()
        .read_words(area, &mut words)
        .expect("its words");
    (area, words)
}

/// `line` run as a command: its refusal, if it gives one.
fn cli(s: &mut Session, line: &str) -> Result<(), (u32, String)> {
    let mut os = s.kernel.os();
    match command(&mut os, line) {
        Ok(()) => Ok(()),
        Err(Fail::Error(block)) => Err(refusal(&mut os, block)),
        Err(other) => panic!("{line}: {other:?}"),
    }
}

/// `Wimp_SlotSize`'s current slot, next slot and free pool, read.
fn slots(s: &mut Session) -> [u32; 3] {
    let regs = swi(s, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX]).expect("read");
    [regs.r[0], regs.r[1], regs.r[2]]
}

fn memory_limit(s: &mut Session) -> u32 {
    swi(s, GET_ENV, &[]).expect("the environment").r[1]
}

/// `OS_Byte` 106's setting, read and put back.
fn selection(s: &mut Session) -> u32 {
    let old = swi(s, BYTE, &[POINTER, 0]).expect("read").r[1];
    swi(s, BYTE, &[POINTER, old]).expect("put back");
    old
}

fn select(s: &mut Session, setting: u32) {
    swi(s, BYTE, &[POINTER, setting]).expect("selected");
}

/// The pointer's colours 1 to 3 as `OS_ReadPalette` gives them, `&BBGGRR00`.
fn pointer_colours(s: &mut Session) -> [u32; 3] {
    [1, 2, 3].map(|colour| {
        swi(s, READ_PALETTE, &[colour, POINTER_COLOUR])
            .expect("read")
            .r[2]
            & !0xFF
    })
}

#[test]
fn the_slots_are_the_space_below_the_limit_the_next_one_and_the_free_pool() {
    let mut s = wimp_session();
    let [current, next, free] = slots(&mut s);
    assert_eq!(current, memory_limit(&mut s) - APPLICATION);
    assert_eq!(next, FIRST_NEXT, "a megabyte, as RISC OS 5 starts it");
    let pool = swi(&mut s, READ_DYNAMIC_AREA, &[FREE_POOL])
        .expect("the free pool")
        .r[1];
    assert_eq!(free, pool);
}

#[test]
fn the_current_slot_follows_the_memory_limit_and_asking_for_one_changes_nothing() {
    let mut s = wimp_session();
    swi(&mut s, CHANGE_ENVIRONMENT, &[0, 0x4_8000]).expect("the limit lowered");
    assert_eq!(slots(&mut s)[0], 0x4_0000);
    let asked = swi(&mut s, wimp::SLOT_SIZE, &[0x1000, u32::MAX]).expect("asked");
    assert_eq!(asked.r[0], 0x4_0000, "a current slot is a task's to change");
    assert_eq!(memory_limit(&mut s), 0x4_8000, "the limit left as it was");
}

#[test]
fn r1_sets_the_next_slot_in_whole_pages_unless_it_is_minus_one() {
    let mut s = wimp_session();
    for (asked, kept) in [
        (0x1001, 0x2000),
        (u32::MAX, 0x2000),
        (0, 0),
        (0xFFFF_FFFE, 0),
        (FIRST_NEXT, FIRST_NEXT),
    ] {
        let regs = swi(&mut s, wimp::SLOT_SIZE, &[u32::MAX, asked]).expect("set");
        assert_eq!(regs.r[1], kept, "{asked:#X}");
    }
}

#[test]
fn wimp_slot_sets_the_next_slot_in_each_form_a_size_takes() {
    let mut s = wimp_session();
    for (line, next) in [
        ("WimpSlot -next 64K", 0x1_0000),
        ("WimpSlot -next 4097", 0x2000),
        ("WimpSlot -next &10000", 0x1_0000),
        ("WimpSlot -next 2_1000", 0x1000),
        ("WimpSlot -next 4096M", 0),
        ("WimpSlot -next 5G", 0x4000_0000),
        ("WimpSlot -next 1k", 0x1000),
        ("WimpSlot 1K 2K 12K", 0x3000),
    ] {
        assert_eq!(cli(&mut s, line), Ok(()), "{line}");
        assert_eq!(slots(&mut s)[1], next, "{line}");
    }
}

#[test]
fn wimp_slot_refuses_a_minimum_past_the_current_slot_in_signed_kibibytes() {
    let mut s = wimp_session();
    let current = slots(&mut s)[0];
    let no_room = |kibibytes: &str| {
        Err((
            0x1C1,
            format!("The application needs {kibibytes}K of free memory to start"),
        ))
    };
    assert_eq!(cli(&mut s, &format!("WimpSlot -min {current}")), Ok(()));
    assert_eq!(
        cli(&mut s, &format!("WimpSlot -min {}", current + 1)),
        no_room(&(current >> 10).to_string()),
        "a byte past it, rounded down"
    );
    assert_eq!(cli(&mut s, "WimpSlot -min 3145728001"), no_room("-1122304"));
    assert_eq!(cli(&mut s, "WimpSlot -min 4294967295"), no_room("-1"));
    assert_eq!(
        cli(&mut s, "WimpSlot -min 4096M"),
        Ok(()),
        "a size wrapped to nought"
    );
    assert_eq!(cli(&mut s, "WimpSlot -min 640K -max 640K"), Ok(()));
    assert_eq!(
        slots(&mut s)[..2],
        [current, FIRST_NEXT],
        "neither slot changed"
    );
}

#[test]
fn wimp_slot_reads_min_then_max_then_next_and_a_refusal_sets_nothing_after_it() {
    let mut s = wimp_session();
    for (line, number) in [
        ("WimpSlot -next 8K -min x", 0x16B),
        ("WimpSlot -min 5G -next 8K", 0x1C1),
        ("WimpSlot -next x -min 5G", 0x1C1),
        ("WimpSlot -min 5G -max x", 0x1C1),
        ("WimpSlot -next 8K -max 1x", 0x16B),
        ("WimpSlot -max 4294967296 -next 8K", 0x16C),
    ] {
        assert_eq!(cli(&mut s, line).map_err(|(n, _)| n), Err(number), "{line}");
        assert_eq!(slots(&mut s)[1], FIRST_NEXT, "{line}: the next slot kept");
    }
}

#[test]
fn wimp_slot_s_parameters_are_refused_as_recorded() {
    let mut s = wimp_session();
    for (line, number) in [
        ("WimpSlot", 0xDC),
        ("WimpSlot 1K 2K 3K 4K", 0x1EA),
        ("WimpSlot 1K 2K 3K 4K 5K 6K 7K", 0xDC),
        ("WimpSlot -min 1K -min 2K", 0x1EB),
        ("WimpSlot -min", 0x1EA),
        ("WimpSlot -fred 1K", 0x1EA),
        ("WimpSlot -fred -next 12K", 0x1EA),
        ("WimpSlot -x", 0x1EA),
        ("WimpSlot -min 1x", 0x16B),
        ("WimpSlot -min 1K2", 0x16B),
        ("WimpSlot -min 1KK", 0x16B),
        ("WimpSlot -min K", 0x16B),
        ("WimpSlot -next 4294967296", 0x16C),
    ] {
        assert_eq!(cli(&mut s, line).map_err(|(n, _)| n), Err(number), "{line}");
    }
}

#[test]
fn pointer_sets_the_arrow_into_shape_1_in_its_colours_following_the_mouse() {
    let mut s = wimp_session();
    select(&mut s, UNLINKED | 1);
    assert_eq!(cli(&mut s, "Pointer"), Ok(()));
    assert_eq!(selection(&mut s), 1, "shape 1, following the mouse");
    assert_eq!(
        pointer_colours(&mut s),
        [0xFFFF_0000, 0x9900_0000, 0x0000_FF00],
        "cyan, dark blue and red, as RISC OS 5 sets them"
    );
    let mut pixels = Vec::new();
    let view = tairix_riscos_vdu::display::pointer(&mut s.kernel.os(), &mut pixels)
        .expect("read")
        .expect("a pointer");
    assert_eq!(view.active, (0, 0), "the tip");
    assert_eq!(
        (view.width, view.height),
        (12, 17),
        "the arrow, square pixels for square pixels"
    );
    let at = |column: u32, row: u32| pixels[(row * view.width + column) as usize];
    assert_eq!(at(0, 0), 2, "the tip outlined");
    assert_eq!(at(1, 5), 1, "the body filled");
    assert_eq!(at(11, 0), 0, "clear past it");
}

#[test]
fn pointer_s_arrow_is_scaled_to_a_screen_of_tall_pixels() {
    let mut s = wimp_session();
    for byte in [22, 12] {
        swi(&mut s, WRITE_C, &[byte]).expect("mode 12");
    }
    assert_eq!(cli(&mut s, "Pointer 1"), Ok(()));
    let mut pixels = Vec::new();
    let view = tairix_riscos_vdu::display::pointer(&mut s.kernel.os(), &mut pixels)
        .expect("read")
        .expect("a pointer");
    assert_eq!(
        (view.width, view.height),
        (12, 8),
        "half the rows, rounded down as a scaled plot takes them"
    );
}

#[test]
fn pointer_reads_only_its_parameter_s_first_character() {
    let mut s = wimp_session();
    for (given, from_off, from_on) in [
        ("0", 0, 0),
        ("0x", 0, 0),
        ("01", 0, 0),
        ("1x", 1, 1),
        ("10", 1, 1),
        ("2", 0, 1),
        ("255", 0, 1),
    ] {
        let line = format!("Pointer {given}");
        select(&mut s, 0);
        assert_eq!(cli(&mut s, &line), Ok(()), "{line}");
        assert_eq!(selection(&mut s), from_off, "{line}, from off");
        select(&mut s, 1);
        assert_eq!(cli(&mut s, &line), Ok(()), "{line}");
        assert_eq!(selection(&mut s), from_on, "{line}, from on");
    }
    for given in ["3", "9x", "&1", "-1", "x1", "\"1\""] {
        let line = format!("Pointer {given}");
        assert_eq!(
            cli(&mut s, &line),
            Err((BAD_POINTER.0, BAD_POINTER.1.to_string())),
            "{line}"
        );
    }
    assert_eq!(
        cli(&mut s, "Pointer 1 2").map_err(|(n, _)| n),
        Err(0xDC),
        "one parameter at most"
    );
}

#[test]
fn a_desktop_call_is_refused_naming_itself_and_one_past_the_table_out_of_range() {
    let mut s = wimp_session();
    let needs = |name: &str| {
        Err((
            0x280,
            format!("Wimp_{name} is a call of the Window Manager TAIRiX Bridge does not make"),
        ))
    };
    assert_eq!(
        swi(&mut s, chunk::WIMP + 0x31, &[]).map(drop),
        needs("TransferBlock")
    );
    assert_eq!(
        swi(&mut s, chunk::WIMP + 0x01, &[]).map(drop),
        Err((0x281, "That Wimp call cannot be made from here".into())),
        "one provided, refused a program that is no task"
    );
    assert_eq!(
        swi(&mut s, chunk::WIMP + 0x3D, &[]).map(drop),
        needs("AutoScroll"),
        "the last"
    );
    assert_eq!(
        swi(&mut s, chunk::WIMP + 0x3E, &[])
            .map(drop)
            .map_err(|(n, _)| n),
        Err(0x110),
        "past the table"
    );
}

#[test]
fn a_reinitialised_window_manager_starts_its_next_slot_afresh() {
    let mut s = wimp_session();
    assert_eq!(cli(&mut s, "WimpSlot -next 8K"), Ok(()));
    assert_eq!(cli(&mut s, "RMReInit WindowManager"), Ok(()));
    assert_eq!(slots(&mut s)[1], FIRST_NEXT);
    assert_eq!(cli(&mut s, "Pointer"), Ok(()), "its arrow there again");
    assert_eq!(selection(&mut s), 1);
}

#[test]
fn rmensure_finds_the_window_manager_at_risc_os_5_s_version() {
    let mut s = wimp_session();
    assert_eq!(cli(&mut s, "RMEnsure WindowManager 5.87 Error old"), Ok(()));
    assert_eq!(
        cli(&mut s, "RMEnsure WindowManager 5.88 Error old").map_err(|(_, text)| text),
        Err("old".to_string())
    );
}

/// Where the current context's screen area lies.
fn screen_at(s: &mut Session) -> u32 {
    swi(
        s,
        READ_DYNAMIC_AREA,
        &[tairix_riscos_kernel::memory::SCREEN],
    )
    .expect("a screen area")
    .r[0]
}

/// Every context's own screen lies at the one place the shared layout keeps
/// for screens, and every Wimp task's context holds the desktop's, so the
/// 26-bit window holds them however many tasks run.
#[test]
fn a_shared_session_holds_a_screen_for_every_context_it_launches() {
    let mut s = with_files(Kind::Shared, &[]);
    let place = screen_at(&mut s);
    let mut desktop = None;
    for _ in 0..8 {
        s.kernel.os().launch_context().expect("launched");
        assert_eq!(screen_at(&mut s), place, "its own at the place");
        s.kernel
            .os()
            .show_desktop(true)
            .expect("the desktop's mode");
        let held = screen_at(&mut s);
        assert_ne!(held, place);
        assert_eq!(*desktop.get_or_insert(held), held, "the one desktop");
    }
}

#[test]
fn icon_sprites_merges_in_every_kind_of_session_the_pool_moving_as_it_grows_and_kept_reachable() {
    for kind in [Kind::RiscOs5, Kind::Shared, Kind::Archimedes] {
        let files: Vec<(String, Vec<u8>)> = (0..6)
            .map(|k| (format!("F{k}"), sprite_file(&format!("f{k}x"), 20)))
            .collect();
        let named: Vec<(&str, Vec<u8>)> = files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.clone()))
            .collect();
        let mut s = with_files(kind, &named);
        let (first_area, words) = ram_pool(&mut s);
        assert_eq!(
            words,
            [0x100, 0, 0x100, 0x100],
            "{kind:?}: empty, as RISC OS 5's"
        );
        let mut moved = false;
        for k in 0..6 {
            cli(&mut s, &format!("IconSprites HostFS:$.F{k}")).expect("merged");
            let (area, [size, count, first, free]) = ram_pool(&mut s);
            moved |= area != first_area;
            assert_eq!(
                (count, first, free),
                (20 * (k + 1), 0x100, 0x100 + 48 * count),
                "{kind:?}"
            );
            assert_eq!(size, free, "{kind:?}: cut back to what it holds");
            if !matches!(kind, Kind::RiscOs5) {
                assert!(area + size < 1 << 26, "{kind:?}: within 26-bit reach");
            }
        }
        assert!(moved, "{kind:?}: the pool outgrew its first block");
        for k in 0..6 {
            for n in [0, 19] {
                assert!(pooled(&mut s, &format!("f{k}x{n}")), "{kind:?}: f{k}x{n}");
            }
        }
        cli(&mut s, "Pointer 1").expect("the arrow found in the ROM pool");
    }
}

/// A session whose disc is `tree`.
fn on_disc(tree: &Tree) -> Session {
    session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: &MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: Some(tree),
    })
}

#[test]
fn filer_boot_runs_an_application_s_boot_or_else_merges_its_sprites() {
    let tree = Tree::new()
        .dir(DISC)
        .file(
            &format!("{DISC}/!Booted/!Boot,feb"),
            b"Set Filer$Booted yes\n",
        )
        .file(
            &format!("{DISC}/!Booted/!Sprites,ff9"),
            &sprite_file("booted", 1),
        )
        .file(
            &format!("{DISC}/!Sprited/!Sprites,ff9"),
            &sprite_file("sprited", 1),
        )
        .dir(&format!("{DISC}/!Bare"));
    let mut s = on_disc(&tree);
    cli(&mut s, "Filer_Boot HostFS:$.!Booted").expect("booted");
    let booted = s.kernel.os().variable_text(b"Filer$Booted").expect("read");
    assert_eq!(booted.as_deref(), Some(&b"yes"[..]));
    assert!(
        !pooled(&mut s, "booted0"),
        "its !Boot run, its sprites left to it"
    );
    cli(&mut s, "Filer_Boot HostFS:$.!Sprited").expect("booted");
    assert!(pooled(&mut s, "sprited0"), "no !Boot: its sprites merged");
    assert_eq!(
        cli(&mut s, "Filer_Boot HostFS:$.!Bare"),
        Ok(()),
        "nothing to boot"
    );
}

#[test]
fn filer_run_starts_what_it_names_once_the_command_has_returned() {
    let tree = Tree::new().dir(DISC).file(&format!("{DISC}/Prog,ffb"), b"");
    let mut s = on_disc(&tree);
    assert_eq!(
        cli(&mut s, "Filer_Run HostFS:$.Nowhere").map_err(|(number, _)| number),
        Err(0xD6),
        "what names nothing refused at once, as RISC OS 5.30 refuses it"
    );
    assert!(s.kernel.os().take_start().is_none());
    cli(&mut s, "Filer_Run HostFS:$.Prog").expect("asked");
    let start = s.kernel.os().take_start().expect("a start");
    assert_eq!(
        (start.line.as_slice(), start.slot),
        (&b"Run HostFS:$.Prog"[..], FIRST_NEXT)
    );
    let mut os = s.kernel.os();
    let context = os.context();
    os.start_made(start.id, context);
    assert_eq!(os.started(start.id), None, "not followed: let go once made");
}

/// The lines of every start asked, in order.
fn asked(s: &mut Session) -> Vec<String> {
    core::iter::from_fn(|| s.kernel.os().take_start())
        .map(|start| String::from_utf8(start.line).expect("a line"))
        .collect()
}

#[test]
fn desktop_starts_its_command_or_each_line_of_its_file_in_order() {
    let tree = Tree::new().dir(DISC).file(
        &format!("{DISC}/Boot,feb"),
        b"| The desktop's first tasks\nFiler_Boot HostFS:$.!App\n\n  Run HostFS:$.!App  \nSet Desktop$Last 1\n",
    );
    let mut s = on_disc(&tree);
    cli(&mut s, "Desktop").expect("started nothing");
    assert_eq!(asked(&mut s), [""; 0], "the desktop already runs");
    cli(&mut s, "Desktop Run HostFS:$.!App").expect("started");
    assert_eq!(asked(&mut s), ["Run HostFS:$.!App"]);
    cli(&mut s, "Desktop -File HostFS:$.Boot").expect("started");
    assert_eq!(
        asked(&mut s),
        [
            "Filer_Boot HostFS:$.!App",
            "Run HostFS:$.!App",
            "Set Desktop$Last 1"
        ],
        "comments and blank lines passed over"
    );
    assert!(cli(&mut s, "Desktop -File HostFS:$.Absent").is_err());
}

/// CMOS byte `at`.
fn cmos(s: &mut Session, at: u8) -> u8 {
    s.kernel.os().read_cmos(at).expect("read")
}

/// What `*<line>` writes, through a file on `tree`.
fn written(s: &mut Session, tree: &Tree, line: &str) -> Vec<u8> {
    cli(s, &format!("{line} {{ > HostFS:$.Out }}")).expect("written");
    tree.bytes(&format!("{DISC}/Out")).expect("a file")
}

#[test]
fn the_wimp_s_keywords_are_kept_in_cmos_as_risc_os_5_30_keeps_them() {
    let tree = Tree::new().dir(DISC);
    let mut s = on_disc(&tree);
    let set = |s: &mut Session, line: &str| cli(s, &format!("Configure {line}")).expect(line);
    set(&mut s, "WimpFlags 256");
    assert_eq!(
        cmos(&mut s, 0xC5),
        0xFF,
        "a value past what the byte holds made its most"
    );
    set(&mut s, "WimpFont 8");
    assert_eq!((cmos(&mut s, 0x8C) >> 1) & 0xF, 8);
    for (delay, nibble, tens) in [
        (7, 7 ^ 5, 0),
        (17, 15 ^ 5, 0),
        (20, 2 ^ 5, 1),
        (200, 15 ^ 5, 1),
    ] {
        set(&mut s, &format!("WimpDragDelay {delay}"));
        assert_eq!(
            (cmos(&mut s, 0xDD) & 0xF, cmos(&mut s, 0xDE) & 1),
            (nibble, tens),
            "{delay} deciseconds: in tens past fifteen, 16 to 19 as 15, at most 150"
        );
    }
    set(&mut s, "WimpAutoScrollDelay 100");
    assert_eq!(
        (cmos(&mut s, 0xDD) >> 4, (cmos(&mut s, 0xDE) >> 1) & 1),
        (0xA ^ 5, 1)
    );
    set(&mut s, "WimpDragMove 12");
    assert_eq!((cmos(&mut s, 0xDE) >> 2) & 0x1F, 3 ^ 8);
    set(&mut s, "WimpIconBarSpeed 75");
    assert_eq!(cmos(&mut s, 0x17) >> 5, 2 ^ 4, "rounded down to 50");
    set(&mut s, "WimpIconBarAcceleration 1500");
    assert_eq!(cmos(&mut s, 0x1B) >> 5, 6 ^ 3, "rounded down to 1000");
    for (line, at, bit) in [
        ("WimpSpritePrecedence rom", 0x8C, 5),
        ("WimpButtonType Release", 0x8C, 6),
        ("WimpIconiseButton On", 0xDE, 7),
        ("WimpAutoFrontIconBar Off", 0x16, 7),
        ("WimpClickSubmenu On", 0xBC, 0),
    ] {
        set(&mut s, line);
        assert_eq!(cmos(&mut s, at) >> bit & 1, 1, "{line}");
    }
    assert!(cli(&mut s, "Configure WimpButtonType Sideways").is_err());
    assert_eq!(
        written(&mut s, &tree, "Status WimpFlags"),
        b"WimpFlags  255\n\r",
        "aligned as RISC OS 5.30's Window Manager aligns its lines"
    );
    for (keyword, shown) in [
        ("WimpFont", &b"WimpFont   8\n\r"[..]),
        ("WimpDragDelay", b"WimpDragDelay  150 * 1/10 second\n\r"),
        ("WimpDragMove", b"WimpDragMove  12 OS Units\n\r"),
        (
            "WimpIconBarSpeed",
            b"WimpIconBarSpeed  50 OS Units / second\n\r",
        ),
        (
            "WimpIconBarAcceleration",
            b"WimpIconBarAcceleration  1000 OS Units / second\xB2\n\r",
        ),
        ("WimpSpritePrecedence", b"WimpSpritePrecedence  ROM\n\r"),
        (
            "WimpDoubleClickDelay",
            b"WimpDoubleClickDelay  10 * 1/10 second\n\r",
        ),
    ] {
        assert_eq!(written(&mut s, &tree, &format!("Status {keyword}")), shown);
    }
    let listing = String::from_utf8_lossy(&written(&mut s, &tree, "Configure")).into_owned();
    assert!(
        listing.contains("WimpSpritePrecedence  RAM|ROM\n\r"),
        "{listing}"
    );
    assert!(listing.contains("WimpDragDelay  <D>\n\r"), "{listing}");
}

/// `Wimp_ReadSysInfo` `reason`'s first three registers.
fn sys_info(s: &mut Session, reason: u32) -> [u32; 3] {
    let regs = swi(s, wimp::READ_SYS_INFO, &[reason]).expect("answered");
    [regs.r[0], regs.r[1], regs.r[2]]
}

#[test]
fn read_sys_info_gives_the_configured_measures_and_the_pools_by_precedence() {
    let mut s = wimp_session();
    let pools = swi(&mut s, wimp::BASE_OF_SPRITES, &[]).expect("the pools");
    let (rom, ram) = (pools.r[0], pools.r[1]);
    assert_eq!(
        sys_info(&mut s, 16)[..2],
        [rom, ram],
        "the pool looked in last, then first"
    );
    assert_eq!(
        sys_info(&mut s, 17)[..2],
        [50, 0],
        "the auto-scroll delay, in centiseconds"
    );
    assert_eq!(
        sys_info(&mut s, 23)[..2],
        [32, 50],
        "a drag's distance and delay"
    );
    assert_eq!(sys_info(&mut s, 24)[..2], [32, 100], "a double click's");
    for line in [
        "Configure WimpSpritePrecedence ROM",
        "Configure WimpAutoScrollDelay 7",
        "Configure WimpDragDelay 7",
        "Configure WimpDragMove 12",
        "Configure WimpDoubleClickDelay 9",
        "Configure WimpDoubleClickMove 20",
    ] {
        cli(&mut s, line).expect(line);
    }
    assert_eq!(sys_info(&mut s, 16)[..2], [ram, rom]);
    assert_eq!(sys_info(&mut s, 17)[0], 70);
    assert_eq!(sys_info(&mut s, 23)[..2], [12, 70]);
    assert_eq!(sys_info(&mut s, 24)[..2], [20, 90]);
    assert_eq!(sys_info(&mut s, 21), [u32::MAX, u32::MAX, 0x5B]);
    assert_eq!(
        sys_info(&mut s, 9)[0],
        0,
        "no tool sprites: the desktop draws its furniture"
    );
    assert_eq!(sys_info(&mut s, 8)[1], 0, "no symbol font");
    for refused in [10, 11, 12, 14, 15, 18, 22, 25] {
        assert_eq!(
            swi(&mut s, wimp::READ_SYS_INFO, &[refused])
                .map(drop)
                .map_err(|(number, _)| number),
            Err(0x29E),
            "reason {refused}"
        );
    }
}

#[test]
fn wimp_write_dir_sets_the_direction_read_sys_info_gives() {
    let mut s = wimp_session();
    assert_eq!(sys_info(&mut s, 4)[0], 0);
    cli(&mut s, "WimpWriteDir 1").expect("set");
    assert_eq!(sys_info(&mut s, 4)[0], 1, "the territory's opposite");
    cli(&mut s, "WimpWriteDir 2").expect("taken");
    assert_eq!(sys_info(&mut s, 4)[0], 1, "another number changes nothing");
    cli(&mut s, "WimpWriteDir 0").expect("set");
    assert_eq!(sys_info(&mut s, 4)[0], 0);
    assert_eq!(
        cli(&mut s, "WimpWriteDir x").map_err(|(n, _)| n),
        Err(0x16B)
    );
    assert_eq!(cli(&mut s, "WimpWriteDir").map_err(|(n, _)| n), Err(0xDC));
}

#[test]
fn wimp_kill_sprite_takes_a_sprite_out_of_the_ram_pool() {
    let mut s = with_files(Kind::RiscOs5, &[("Two", sprite_file("pair", 2))]);
    cli(&mut s, "IconSprites HostFS:$.Two").expect("merged");
    assert!(pooled(&mut s, "pair0") && pooled(&mut s, "pair1"));
    cli(&mut s, "WimpKillSprite pair0").expect("killed");
    assert!(
        !pooled(&mut s, "pair0") && pooled(&mut s, "pair1"),
        "that one alone"
    );
    assert_eq!(
        cli(&mut s, "WimpKillSprite pair0").map_err(|(n, _)| n),
        Err(0x86),
        "\"Sprite doesn't exist\""
    );
}

/// A palette file: each colour's `VDU 19` with its kind, `kinds` the kinds
/// of the border's and the pointer's.
fn palette_file(entries: usize, kinds: [u8; 2]) -> Vec<u8> {
    (0..entries)
        .flat_map(|n| {
            let kind = match n {
                0..16 => 16,
                16 => kinds[0],
                _ => kinds[1],
            };
            let n = u8::try_from(n).expect("small");
            [19, n, kind, n * 12, n * 7 + 1, 255 - n * 9]
        })
        .collect()
}

#[test]
fn wimp_palette_sets_the_colours_of_a_file_of_twenty_vdu_19s() {
    let tree = Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Pal,fed"), &palette_file(20, [24, 25]))
        .file(&format!("{DISC}/Plain,fed"), &palette_file(20, [16, 16]))
        .file(&format!("{DISC}/Short,fed"), &palette_file(16, [16, 16]));
    let mut bad = palette_file(20, [24, 25]);
    bad[2] = 24;
    let tree = tree.file(&format!("{DISC}/Bad,fed"), &bad);
    let mut s = on_disc(&tree);
    let palette = |s: &mut Session| {
        swi(s, wimp::READ_PALETTE, &[0, BLOCK]).expect("read");
        let mut words = [0; 20];
        s.kernel
            .os()
            .read_words(BLOCK, &mut words)
            .expect("its words");
        words.map(|word| word & !0xFF)
    };
    let before = palette(&mut s);
    for (file, refusal) in [("Short", 0x2A8), ("Bad", 0x294), ("Nowhere", 0xD6)] {
        assert_eq!(
            cli(&mut s, &format!("WimpPalette HostFS:$.{file}")).map_err(|(n, _)| n),
            Err(refusal),
            "{file}"
        );
        assert_eq!(palette(&mut s), before, "{file} changed nothing");
    }
    cli(&mut s, "WimpPalette HostFS:$.Pal").expect("set");
    let colour = |n: u32| (255 - n * 9) << 24 | (n * 7 + 1) << 16 | (n * 12) << 8;
    let after = palette(&mut s);
    assert_eq!(
        after[2],
        colour(2) & 0xF0F0_F000,
        "the Wimp's colours kept to four bits a gun"
    );
    assert_eq!(
        after[16..],
        [colour(16), colour(17), colour(18), colour(19)],
        "the border's and the pointer's too"
    );
    cli(&mut s, "WimpPalette HostFS:$.Plain").expect("taken as RISC OS 5.30 takes it");
}

#[test]
fn the_wimp_s_furniture_commands_check_what_they_are_given() {
    let tree = Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Tools,ff9"), &sprite_file("t", 1));
    let mut s = on_disc(&tree);
    cli(&mut s, "ToolSprites").expect("the default tools");
    cli(&mut s, "ToolSprites HostFS:$.Tools").expect("taken");
    assert_eq!(
        cli(&mut s, "ToolSprites HostFS:$.Nowhere").map_err(|(n, _)| n),
        Err(0xD6)
    );
    cli(&mut s, "WimpVisualFlags").expect("none");
    cli(
        &mut s,
        "WimpVisualFlags -3DWindowBorders -ButtonColour &FF8000",
    )
    .expect("a colour");
    cli(&mut s, "WimpVisualFlags -3DWindowBorders -All").expect("switches");
    assert!(cli(&mut s, "WimpVisualFlags -Bogus").is_err());
    assert_eq!(cli(&mut s, "WimpMode").map_err(|(n, _)| n), Err(0xDC));
    assert_eq!(cli(&mut s, "WimpMode x").map_err(|(n, _)| n), Err(0x1EA));
}

#[test]
fn a_change_of_the_desktop_s_text_is_told_every_task_at_its_poll_the_face_found_again() {
    let mut s = common::font_session(None);
    common::initialise(&mut s, "Probe", Some(&[]));
    drained_with(&mut s, NULLS_MASKED);
    let shown = s.kernel.os().desktop_font();
    let larger = tairix_riscos_kernel::desktop::DesktopFont {
        size: Some(shown.size.unwrap_or(192) + 64),
        ..shown
    };
    s.kernel.os().set_desktop_font(larger);
    let told: Vec<u32> = drained_with(&mut s, NULLS_MASKED)
        .into_iter()
        .filter(|&(reason, words)| reason == 17 && words[4] == 0x400CF)
        .map(|(_, words)| words[5])
        .collect();
    let after = sys_info(&mut s, 8)[0];
    assert_eq!(told, [after], "told once, with the face found again");
    // Font_ReadDefn: R3 the font's height in sixteenths of a point.
    let height = |s: &mut Session, handle: u32| {
        swi(s, chunk::FONT + 3, &[handle, BLOCK, 0])
            .expect("defined")
            .r[3]
    };
    assert_eq!(
        height(&mut s, after),
        u32::from(larger.size.expect("a size")),
        "at the new size"
    );
    let size = s.kernel.os().variable_text(b"Wimp$FontSize").expect("read");
    assert_eq!(
        size.as_deref(),
        larger
            .size
            .map(|size| size.to_string().into_bytes())
            .as_deref(),
        "the size the Font Manager keeps follows"
    );
    assert!(
        drained_with(&mut s, NULLS_MASKED).is_empty(),
        "told no more"
    );
}

#[test]
fn filters_lists_each_kind_the_newest_first_with_its_task_as_risc_os_5_30_lays_it_out() {
    use tairix_riscos_kernel::swi::filter;
    let tree = Tree::new().dir(DISC);
    let mut s = on_disc(&tree);
    let task = common::initialise(&mut s, "A task named at length", Some(&[]));
    let names: [&[u8]; 5] = [
        b"Alpha",
        b"Bravo",
        b"A filter named past its column",
        b"Delta",
        b"Echo",
    ];
    let name = |n: usize| common::NAME + 40 * u32::try_from(n).expect("small");
    for (n, text) in names.iter().enumerate() {
        let mut terminated = text.to_vec();
        terminated.push(b'\r');
        s.kernel
            .os()
            .write_bytes(name(n), &terminated)
            .expect("a name");
    }
    // Never called: nothing polls.
    let routine = 0x8000;
    for (number, low) in [
        (filter::REGISTER_PRE_FILTER, [name(0), routine, 0, task, 0]),
        (filter::REGISTER_PRE_FILTER, [name(1), routine, 0, 0, 0]),
        (filter::REGISTER_POST_FILTER, [name(2), routine, 0, task, 1]),
        (filter::REGISTER_RECT_FILTER, [name(3), routine, 0, 0, 0]),
        (filter::REGISTER_COPY_FILTER, [name(4), routine, 0, task, 0]),
    ] {
        swi(&mut s, number, &low).expect("registered");
    }
    let listed = written(&mut s, &tree, "Filters");
    let lines = [
        "Pre-filters, called as a poll begins:",
        "Filter              Task                    ",
        "------              ----                    ",
        "Bravo               Every task              ",
        "Alpha               A task named at lengt   ",
        "",
        "Post-filters, called with each event a poll gives:",
        "Filter              Task                    Mask                    ",
        "------              ----                    ----                    ",
        "A filter named pa   A task named at lengt   00000001",
        "",
        "Rectangle filters, called as each rectangle of a redraw begins:",
        "Filter              Task                    ",
        "------              ----                    ",
        "Delta               Every task              ",
        "",
        "Post-rectangle filters, called once a rectangle's background is drawn:",
        "Filter              Task                    ",
        "------              ----                    ",
        "",
        "Post-icon filters, called once a rectangle's icons are drawn:",
        "Filter              Task                    ",
        "------              ----                    ",
        "",
        "Copy filters, called before part of a window is copied:",
        "Filter              ",
        "------              ",
        "Echo                ",
    ];
    let expected = lines.join("\n\r") + "\n\r";
    assert_eq!(String::from_utf8_lossy(&listed), expected);

    swi(
        &mut s,
        filter::REGISTER_POST_ICON_FILTER,
        &[name(0), routine, 0, 0x1_2345],
    )
    .expect("registered");
    assert_eq!(
        cli(&mut s, "Filters").map_err(|(number, _)| number),
        Err(0x81_F402),
        "a task the Task Manager knows nothing of refused as it refuses it"
    );
    assert_eq!(
        cli(&mut s, "Filters x").map_err(|(number, _)| number),
        Err(0xDC),
        "it takes nothing"
    );
}

/// A task's filters go when it closes down, as genuine RISC OS 5.30 lets
/// them go; those for every task stay.
#[test]
fn a_task_s_filters_go_when_it_closes_down() {
    use tairix_riscos_kernel::swi::filter;
    let tree = Tree::new().dir(DISC);
    let mut s = on_disc(&tree);
    let task = common::initialise(&mut s, "Closing", Some(&[]));
    let name = |n: u32| common::NAME + 40 * n;
    for (n, text) in [&b"Kept\r"[..], &b"Gone\r"[..]].into_iter().enumerate() {
        let n = u32::try_from(n).expect("small");
        s.kernel.os().write_bytes(name(n), text).expect("a name");
    }
    let routine = 0x8000;
    for (number, low) in [
        (filter::REGISTER_PRE_FILTER, [name(0), routine, 0, 0, 0]),
        (filter::REGISTER_PRE_FILTER, [name(1), routine, 0, task, 0]),
    ] {
        swi(&mut s, number, &low).expect("registered");
    }
    swi(&mut s, wimp::CLOSE_DOWN, &[task, common::TASK]).expect("closed");
    let listed = String::from_utf8_lossy(&written(&mut s, &tree, "Filters")).into_owned();
    assert!(listed.contains("Kept"), "{listed}");
    assert!(!listed.contains("Gone"), "{listed}");
}

/// `Wimp_Extend` 13 on `name` with `room` bytes: R0, what R3 was left and
/// what the buffer holds up to its terminator, or the refusal's number.
fn suffixed(s: &mut Session, name: &str, room: u32) -> Result<(u32, u32, Vec<u8>), u32> {
    const NAME_AT: u32 = 0x9600;
    const BUFFER_AT: u32 = 0x9800;
    s.kernel
        .os()
        .write_terminated(NAME_AT, name.as_bytes(), 0, 256)
        .expect("the name");
    s.kernel
        .os()
        .write_bytes(BUFFER_AT, &[0xEE; 64])
        .expect("cleared");
    let regs = common::swi_number(s, wimp::EXTEND, &[13, NAME_AT, BUFFER_AT, room])?;
    let (held, _) = s
        .kernel
        .os()
        .read_until(BUFFER_AT, 64, |b| b == 0 || b == 0xEE)
        .expect("the buffer");
    Ok((regs.r[0], regs.r[3], held))
}

#[test]
fn wimp_extend_13_names_a_sprite_file_for_the_desktop_s_mode_as_risc_os_5_30_does() {
    let tree = Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Spr,ff9"), b"sprites")
        .file(&format!("{DISC}/Spr22,ff9"), b"sprites")
        .file(&format!("{DISC}/Only,ff9"), b"sprites")
        .file(&format!("{DISC}/Suf22,ff9"), b"sprites");
    let mut s = on_disc(&tree);
    let suffixed_name = |held: &str| held.as_bytes().to_vec();
    assert_eq!(
        suffixed(&mut s, "HostFS:$.Spr", 256),
        Ok((0, 256 - 15, suffixed_name("HostFS:$.Spr22"))),
        "the suffixed file found, the buffer less what it took"
    );
    assert_eq!(
        suffixed(&mut s, "HostFS:$.Only", 256),
        Ok((0, 256 - 16, suffixed_name("HostFS:$.Only"))),
        "only the plain one: its name, as long as the suffixed would be taken"
    );
    assert_eq!(
        suffixed(&mut s, "HostFS:$.Suf", 256),
        Ok((0, 256 - 15, suffixed_name("HostFS:$.Suf22")))
    );
    assert_eq!(
        suffixed(&mut s, "HostFS:$.None", 256),
        Err(0xD6),
        "neither found: FileSwitch's refusal"
    );
    assert_eq!(
        suffixed(&mut s, "HostFS:$.Spr", 14),
        Ok((15, u32::MAX, Vec::new())),
        "a buffer a byte short: what it needs, nothing written"
    );
}

#[test]
fn wimp_extend_15_gives_the_slots_in_pages_and_11_the_furniture_s_sizes() {
    let tree = Tree::new().dir(DISC);
    let mut s = on_disc(&tree);
    let pages = swi(&mut s, wimp::EXTEND, &[15, 1, 2, 3]).expect("read");
    let [current, next, free] = slots(&mut s);
    let page = swi(
        &mut s,
        tairix_riscos_kernel::swi::os::READ_MEM_MAP_INFO,
        &[],
    )
    .expect("read")
    .r[0];
    assert_eq!(
        pages.r[..4],
        [current / page, next / page, free / page, 3],
        "the current slot, the next and the free pool, in pages"
    );

    cli(&mut s, "Configure WimpIconiseButton Off").expect("configured");
    s.kernel.os().write_word(BLOCK, 0).expect("generic");
    swi(&mut s, wimp::EXTEND, &[11, BLOCK]).expect("read");
    let mut sizes = [0; 25];
    s.kernel.os().read_words(BLOCK, &mut sizes).expect("read");
    assert_eq!(
        sizes,
        [0, 2, 40, 40, 40, 38, 38, 0, 0, 0, 0, 38, 38, 0, 38, 0, 38, 0, 38, 38, 0, 38, 0, 38, 0],
        "RISC OS 5.30's furniture, every piece there, its lengths none"
    );
    cli(&mut s, "Configure WimpIconiseButton On").expect("configured");
    swi(&mut s, wimp::EXTEND, &[11, BLOCK]).expect("read");
    assert_eq!(
        s.kernel.os().read_word(BLOCK + 40),
        Ok(38),
        "an iconise button where one is configured"
    );
}
