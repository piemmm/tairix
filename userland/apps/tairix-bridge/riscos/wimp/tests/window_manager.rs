//! The Window Manager in a session with FileSwitch and the VDU drivers, held
//! to what genuine RISC OS 5.30 was probed answering outside the desktop, and
//! its sprite pools in every kind of session.

use std::sync::LazyLock;

use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{
    command, machine_session, modules_with, session, shared_session, Session, Setup, DISC,
    SLOT_BYTES,
};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::FREE_POOL;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{
    BYTE, CHANGE_ENVIRONMENT, GET_ENV, READ_DYNAMIC_AREA, READ_PALETTE, WRITE_C,
};
use tairix_riscos_kernel::swi::{chunk, wimp, X};

/// FileSwitch's modules, the VDU drivers' and the Window Manager.
static MODULES: LazyLock<Vec<&'static Builtin>> =
    LazyLock::new(|| modules_with(&[&tairix_riscos_vdu::MODULES, &tairix_riscos_wimp::MODULES]));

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

fn wimp_session() -> Session {
    session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: &MODULES,
        bytes: SLOT_BYTES,
        keys: &[],
        disc: None,
    })
}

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

/// An error block's number and text.
fn refusal(os: &mut Os<'_>, block: u32) -> (u32, String) {
    let number = os.read_word(block).expect("its number");
    let (text, _) = os.read_until(block + 4, 256, |b| b == 0).expect("its text");
    (number, String::from_utf8_lossy(&text).into_owned())
}

/// SWI `number` with R0 onwards `low`: the registers it leaves, or its
/// refusal.
fn swi(s: &mut Session, number: u32, low: &[u32]) -> Result<Regs, (u32, String)> {
    let mut regs = Regs::default();
    regs.r[..low.len()].copy_from_slice(low);
    let mut os = s.kernel.os();
    match os.perform(X | number, &mut regs) {
        Ok(()) => Ok(regs),
        Err(Fail::Error(block)) => Err(refusal(&mut os, block)),
        Err(other) => panic!("SWI {number:#X}: {other:?}"),
    }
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
            format!(
                "Wimp_{name} needs the desktop's Window Manager, which TAIRiX Bridge does not provide"
            ),
        ))
    };
    assert_eq!(swi(&mut s, chunk::WIMP, &[]).map(drop), needs("Initialise"));
    assert_eq!(
        swi(&mut s, chunk::WIMP + 0x01, &[]).map(drop),
        needs("CreateWindow")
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
