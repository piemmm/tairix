//! Deterministic fuzz harness for the Window Manager: every SWI of its chunk
//! and those past it with hostile registers, `*WimpSlot`, `*Pointer` and
//! `*IconSprites` on hostile tails, the last over sprite files whole, salted,
//! noise and of no sprite, and mode changes between them, so the arrow is set
//! into screens of every eigen factor. A filter it registers is no routine or
//! one that returns at once: a hostile routine would run whatever it points
//! at, as RISC OS runs it, and could never return. So is what a dragged box
//! or object is drawn by.
//!
//! A task also drives windows, icons, the caret, redraw, drags of every kind
//! and `Wimp_TextOp` with coordinates at and past every bound a word holds,
//! and polls, the desktop's view of its windows and its drag, and the pointer
//! over them, read as the worker reads them after each call.
//!
//! The invariants, checked after every call:
//!
//! * nothing panics, and every refusal is a value, a pointer off memory
//!   aborting as it does on RISC OS;
//! * a mode change is refused only for the screen memory it cannot take
//!   from a slot grown over the free pool;
//! * a drag told the desktop is one its protocol carries: every place within
//!   the desktop's coordinates, its bounds the right way round, its picture
//!   of the size it says and no larger than the desktop shows;
//! * `Wimp_SlotSize` still answers: the current slot the space below the
//!   memory limit, the next a whole number of pages;
//! * the module, re-initialised after a run, holds none of the RMA it took,
//!   its RAM pool's included, however often merges moved it.

mod common;

use common::sprites::{self, with_sprites};
use common::MODULES;

use tairix_fscopy::fixture::Tree;
use tairix_fuzzseed::Prng;
use tairix_riscos_filing::session::{command, session, Session, Setup, DISC, SLOT_BYTES};
use tairix_riscos_kernel::desktop::drag::{DragLook, DRAG_PICTURE_MOST};
use tairix_riscos_kernel::desktop::wimp::window::{is_backdrop, BACKDROP};
use tairix_riscos_kernel::desktop::{DesktopScreen, Under, COORD_MOST};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::AreaError;
use tairix_riscos_kernel::os::{Fail, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{GET_ENV, PLOT, SPRITE_OP, WRITE_C};
use tairix_riscos_kernel::swi::{chunk, drag_a_sprite, drag_an_object, sprite_op, wimp, X};

const SMOKE_RUNS: u64 = 4;
const CALLS: usize = 200;
/// The chunk's SWIs, and a few past them.
const SWIS: u32 = 0x40;
/// A page, which the next slot is kept in.
const PAGE: u32 = 0x1000;
/// `MOV PC,R14`.
const MOV_PC_R14: u32 = 0xE1A0_F00E;
/// The words a hostile tail is made of.
const WORDS: [&str; 14] = [
    "-min", "-max", "-next", "-n", "-mi", "-fred", "-", "0", "1", "2", "x", "\"\"", "1K2", "-MIN",
];
/// The mode numbers a change picks from: square pixels, tall ones and wide
/// ones, in every depth.
const MODES: [u32; 8] = [0, 1, 9, 12, 13, 19, 27, 28];

/// The sprite files `*IconSprites` is given, each with and without the suffix
/// it tries first.
const FILES: [&str; 6] = ["Spr", "Spr22", "Salt22", "Noise", "None", "Missing"];

/// A sprite file of `sprites` four-by-four sprites in mode 12, named from
/// `first`: an area without its first word.
fn sprite_file(first: u8, sprites: u8) -> Vec<u8> {
    let next: u32 = 44 + 4 * 4;
    let mut file = Vec::new();
    for word in [u32::from(sprites), 16, 16 + next * u32::from(sprites)] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    for k in 0..sprites {
        file.extend_from_slice(&next.to_le_bytes());
        let mut name = [0u8; 12];
        name[..2].copy_from_slice(&[first, b'a' + k]);
        file.extend_from_slice(&name);
        for word in [0u32, 3, 0, 31, 44, 44, 12] {
            file.extend_from_slice(&word.to_le_bytes());
        }
        file.extend((0..16u8).map(|n| n.wrapping_mul(k + 7)));
    }
    file
}

/// The template files `Wimp_OpenTemplate` is given.
const TEMPLATES: [&str; 5] = ["Tmpl", "TSalt", "TNoise", "TWide", "Missing"];
/// The most icons a wide template's window has, and the bytes of text with
/// no terminator its icons' indirected data lies in.
const WIDE_ICONS: usize = 400;
const WIDE_RUN: usize = 2000;
/// The names a template search is given.
const PATTERNS: [&[u8]; 9] = [
    b"wide",
    b"info",
    b"main",
    b"ma*",
    b"*",
    b"#",
    b"MAINX",
    b"",
    b"zzzzzzzzzzzzzz",
];
/// Where in the slot a call's text is written, its blocks lie and its
/// workspace ends.
const TEXT: u32 = APPLICATION + 0x1000;
const BUFFER: u32 = APPLICATION + 0x2000;
const WORKSPACE: u32 = APPLICATION + 0x4000;

/// A template whose window `wide` has up to [`WIDE_ICONS`] indirected text
/// icons, their texts and validation strings anywhere in one run of text
/// with no terminator, many of them shared.
fn wide_template(rng: &mut Prng) -> Vec<u8> {
    let icons = 1 + rng.below(WIDE_ICONS);
    let data = 88 + 32 * icons;
    let place = |rng: &mut Prng| u32::try_from(data + rng.below(WIDE_RUN)).unwrap_or(0);
    let shared: Vec<u32> = (0..=rng.below(8)).map(|_| place(rng)).collect();
    let blocks: Vec<[u32; 8]> = (0..icons)
        .map(|n| {
            let down = i32::try_from(n).unwrap_or(0) * -4;
            let validation = if rng.below(2) == 0 {
                shared[rng.below(shared.len())]
            } else {
                place(rng)
            };
            [
                0,
                (down - 4).cast_unsigned(),
                100,
                down.cast_unsigned(),
                0x0700_0119,
                place(rng),
                validation,
                u32::try_from(rng.below(64)).unwrap_or(0),
            ]
        })
        .collect();
    let mut wide = common::template::window(0x0700_0019, common::template::title(b"Wide"), &blocks);
    wide.extend(core::iter::repeat_n(b'A', WIDE_RUN));
    common::template::template(&[(b"wide", 1, wide)], &[])
}

/// The disc: sprite files whole, one with bytes changed, noise, and one of
/// no sprite; template files whole, changed, noise and wide.
fn disc(rng: &mut Prng) -> Tree {
    let mut salted = sprite_file(b's', 3);
    for _ in 0..=rng.below(8) {
        let at = rng.below(salted.len());
        salted[at] = u8::try_from(rng.below(256)).unwrap_or(0);
    }
    let mut noise = vec![0u8; rng.below(200)];
    rng.fill(&mut noise);
    let none: Vec<u8> = [0u32, 16, 16]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();
    let mut template_salted = common::template::probed();
    for _ in 0..=rng.below(12) {
        let at = rng.below(template_salted.len());
        template_salted[at] = u8::try_from(rng.below(256)).unwrap_or(0);
    }
    let mut template_noise = vec![0u8; rng.below(400)];
    rng.fill(&mut template_noise);
    Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Spr,ff9"), &sprite_file(b'p', 2))
        .file(&format!("{DISC}/Spr22,ff9"), &sprite_file(b'q', 40))
        .file(&format!("{DISC}/Salt22,ff9"), &salted)
        .file(&format!("{DISC}/Noise,ff9"), &noise)
        .file(&format!("{DISC}/None,ff9"), &none)
        .file(&format!("{DISC}/Tmpl,fec"), &common::template::probed())
        .file(&format!("{DISC}/TSalt,fec"), &template_salted)
        .file(&format!("{DISC}/TNoise,fec"), &template_noise)
        .file(&format!("{DISC}/TWide,fec"), &wide_template(rng))
}

/// A template call's registers: a file's name or a search's pattern, the
/// blocks in the slot, a font array or none, and hostile words between.
fn template_registers(session: &mut Session, rng: &mut Prng, swi: u32, registers: &mut [u32]) {
    let mut os = session.kernel.os();
    if swi == wimp::OPEN_TEMPLATE {
        let name = format!("HostFS:$.{}", TEMPLATES[rng.below(TEMPLATES.len())]);
        if os.write_terminated(TEXT, name.as_bytes(), 0, 64).is_ok() {
            registers[1] = TEXT;
        }
        return;
    }
    let mut pattern = PATTERNS[rng.below(PATTERNS.len())].to_vec();
    pattern.push(13);
    if os.write_bytes(TEXT, &pattern).is_ok() {
        registers[5] = TEXT;
    }
    if rng.below(4) != 0 {
        registers[1] = [0, BUFFER][rng.below(2)];
        registers[2] = WORKSPACE;
        registers[3] = WORKSPACE + u32::try_from(rng.below(0x800)).unwrap_or(0);
        registers[4] = [u32::MAX, BUFFER + 0x1000][rng.below(2)];
        registers[6] = [0, 0x28, 0x40, hostile(rng)][rng.below(4)];
    }
}

fn fresh(rng: &mut Prng) -> Session {
    session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules: MODULES.as_slice(),
        bytes: SLOT_BYTES,
        keys: &[],
        disc: Some(&disc(rng)),
    })
}

fn call(session: &mut Session, swi: u32, r: &[u32]) -> Result<Regs, Fail> {
    let mut regs = Regs::default();
    regs.r[..r.len()].copy_from_slice(r);
    session.kernel.os().perform(X | swi, &mut regs)?;
    Ok(regs)
}

/// A hostile register: small, a size near a page or the top, an address in
/// the slot, or anything.
fn hostile(rng: &mut Prng) -> u32 {
    match rng.below(6) {
        0 => rng.next_u32() % 64,
        1 => (rng.next_u32() % 0x100) * PAGE + rng.next_u32() % 3,
        2 => APPLICATION + rng.next_u32() % SLOT_BYTES,
        3 => u32::MAX - rng.next_u32() % 4,
        4 => u32::MAX,
        _ => rng.next_u32(),
    }
}

/// A command tail of hostile words and sizes.
fn tail(rng: &mut Prng) -> String {
    (0..rng.below(8))
        .map(|_| match rng.below(4) {
            0 => String::from(WORDS[rng.below(WORDS.len())]),
            1 => format!(
                "{}{}",
                rng.next_u32() % 5000,
                ["", "K", "M", "G", "k"][rng.below(5)]
            ),
            2 => format!("&{:X}", rng.next_u32()),
            _ => format!("{}", rng.next_u32()),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `Wimp_SlotSize` answers as it must after any call.
fn answering(session: &mut Session) {
    let limit = call(session, GET_ENV, &[]).expect("the environment").r[1];
    let slots = call(session, wimp::SLOT_SIZE, &[u32::MAX, u32::MAX]).expect("the slots read");
    assert_eq!(
        slots.r[0],
        limit.wrapping_sub(APPLICATION),
        "the current slot"
    );
    assert_eq!(
        slots.r[1] % PAGE,
        0,
        "the next slot in pages: {:#X}",
        slots.r[1]
    );
}

/// Whether the error at `block` is one the screen's growth meets: the memory
/// it needs taken by the running application, or not to be moved.
fn screen_memory_refused(session: &mut Session, block: u32) -> bool {
    let number = session
        .kernel
        .os()
        .read_word(block)
        .expect("the error block");
    [
        AreaError::Application,
        AreaError::NotAllMoved,
        AreaError::ApplicationInUse,
    ]
    .iter()
    .filter_map(|refusal| refusal.number_and_token())
    .any(|(refused, _)| refused == number)
}

/// `*IconSprites`'s tail: one of [`FILES`], quoted or not, or hostile words.
fn sprite_file_tail(rng: &mut Prng) -> String {
    match rng.below(4) {
        0 => tail(rng),
        1 => format!("\"HostFS:$.{}\"", FILES[rng.below(FILES.len())]),
        _ => format!("HostFS:$.{}", FILES[rng.below(FILES.len())]),
    }
}

/// A routine in the RMA that returns at once.
fn returning(session: &mut Session) -> u32 {
    let mut os = session.kernel.os();
    let returning = os.rma_claim(4).expect("room");
    os.write_word(returning, MOV_PC_R14)
        .expect("a routine that returns");
    returning
}

fn run(rng: &mut Prng) {
    let mut session = fresh(rng);
    let returning = returning(&mut session);
    let held = common::rma_used(&mut session);
    // Half the runs call as a task, so the calls only a task may make are
    // made with hostile registers too.
    if rng.below(2) == 0 {
        common::initialise(&mut session, "Hostile", None);
    }
    for _ in 0..CALLS {
        // A command one call in four, a mode change one in sixteen, a SWI
        // otherwise.
        let draw = rng.below(16);
        if draw < 4 {
            let line = match rng.below(3) {
                0 => format!("WimpSlot {}", tail(rng)),
                1 => format!("Pointer {}", tail(rng)),
                _ => format!("IconSprites {}", sprite_file_tail(rng)),
            };
            let _ = command(&mut session.kernel.os(), &line);
        } else if draw < 5 {
            let mode = MODES[rng.below(MODES.len())];
            for byte in [22, mode] {
                match call(&mut session, WRITE_C, &[byte]) {
                    Ok(_) => {}
                    Err(Fail::Error(block)) => assert!(
                        screen_memory_refused(&mut session, block),
                        "mode {mode} refused for another reason"
                    ),
                    Err(Fail::Unwind(unwind)) => panic!("mode {mode} unwound: {unwind:?}"),
                }
            }
        } else {
            let swi = chunk::WIMP + rng.next_u32() % SWIS;
            let mut registers: Vec<u32> = (0..8).map(|_| hostile(rng)).collect();
            if swi == wimp::REGISTER_FILTER {
                registers[1] = [0, returning][rng.below(2)];
            }
            if swi == wimp::DRAG_BOX && registers[1].cast_signed() > 0 {
                let window = hostile(rng);
                let block = drag_block(rng, window, returning);
                let written = session.kernel.os().write_words(BUFFER, &block);
                registers[1] = if written.is_ok() { BUFFER } else { 0 };
            }
            if swi == wimp::INITIALISE && rng.below(2) == 0 {
                let named = session
                    .kernel
                    .os()
                    .write_terminated(TEXT, b"Hostile", 0, 64);
                registers[1] = common::TASK;
                registers[2] = if named.is_ok() { TEXT } else { 0 };
            }
            if swi == wimp::OPEN_TEMPLATE || swi == wimp::LOAD_TEMPLATE {
                template_registers(&mut session, rng, swi, &mut registers);
            }
            // A pointer off memory aborts, as it does on RISC OS. A used
            // command window's close waits for a key, which never comes here.
            let prompts = swi == wimp::COMMAND_WINDOW && registers[0] == 0;
            match call(&mut session, swi, &registers) {
                Ok(_) | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => {
                }
                Err(Fail::Unwind(Unwind::Stopped)) if prompts => {}
                Err(Fail::Unwind(unwind)) => panic!("{swi:#X} {registers:X?} unwound: {unwind:?}"),
            }
        }
        answering(&mut session);
    }
    command(&mut session.kernel.os(), "RMReInit WindowManager").expect("re-initialised");
    answering(&mut session);
    assert_eq!(
        common::rma_used(&mut session),
        held,
        "the RMA it took given back"
    );
}

/// A coordinate word: the bound's edges and past them, a word's own
/// extremes, small ones, or anything.
fn extreme(rng: &mut Prng) -> u32 {
    const EDGES: [u32; 10] = [
        0,
        1,
        0x1000_0000,
        0x1000_0001,
        0xF000_0000,
        0xEFFF_FFFF,
        0x7FFF_FFFE,
        0x7FFF_FFFF,
        0x8000_0000,
        u32::MAX,
    ];
    match rng.below(3) {
        0 => EDGES[rng.below(EDGES.len())],
        1 => (rng.next_u32() % 4000).wrapping_sub(2000),
        _ => rng.next_u32(),
    }
}

/// Window handles a call names: one the task made, none, or anything.
fn window_of(rng: &mut Prng, made: &[u32]) -> u32 {
    match (made.is_empty(), rng.below(6)) {
        (false, 0..=3) => made[rng.below(made.len())],
        (_, 4) => u32::MAX,
        _ => hostile(rng),
    }
}

/// `count` coordinate words.
fn words(rng: &mut Prng, count: usize) -> Vec<u32> {
    (0..count).map(|_| extreme(rng)).collect()
}

/// A window block of extreme coordinates and `icons` icons.
fn window_block(rng: &mut Prng, icons: u32) -> Vec<u32> {
    let mut words: Vec<u32> = (0..22).map(|_| extreme(rng)).collect();
    words[6] = [u32::MAX, u32::MAX - 1][rng.below(2)];
    words[7] = rng.next_u32();
    words[14] = rng.next_u32() & !0x100;
    words[16] = 1;
    words[21] = icons;
    for _ in 0..icons {
        words.extend((0..4).map(|_| extreme(rng)));
        words.push(rng.next_u32() & !0x100);
        words.extend([0, 0, 0]);
    }
    words
}

/// The screen in OS units, across and up.
fn screen(session: &mut Session) -> [u32; 2] {
    let screen = session.kernel.os().desktop_screen();
    [screen.width, screen.height].map(|pixels| pixels << screen.eig)
}

/// A window block of a bare window at the back over all of `screen`, or all
/// but some, in any colours.
fn backdrop_block(rng: &mut Prng, screen: [u32; 2]) -> Vec<u32> {
    let mut words = window_block(rng, 0);
    let below = [0, 134, 136, 170][rng.below(4)];
    let [width, height] = screen.map(|side| side + rng.next_u32() % 200);
    words[..6].copy_from_slice(&[0, below, width, height, 0, 0]);
    words[7] = [0x8C0, 0x800, 0x8000_0800, rng.next_u32() | 0x800][rng.below(4)];
    words[10..14].copy_from_slice(&[0, height.wrapping_neg(), width, 0]);
    words
}

/// A window opened over all of the screen or nearly, one just made to be a
/// backdrop or one of those `made`, and drawn on: its handle where it is new.
fn backdrop(session: &mut Session, rng: &mut Prng, made: &[u32]) -> Option<u32> {
    let screen = screen(session);
    let block = backdrop_block(rng, screen);
    let new = (rng.below(2) == 0).then(|| {
        let mut os = session.kernel.os();
        os.write_words(BUFFER, &block).expect("the block");
        call(session, wimp::CREATE_WINDOW, &[0, BUFFER])
    });
    let new = new.and_then(Result::ok).map(|answer| answer.r[0]);
    let window = new.unwrap_or_else(|| window_of(rng, made));
    let [x0, y0, x1, y1] = [block[0], block[1], block[2], block[3]];
    let behind = [u32::MAX, u32::MAX - 1, u32::MAX - 2, window][rng.below(4)];
    let mut os = session.kernel.os();
    os.write_words(BUFFER, &[window, x0, y0, x1, y1, 0, 0, behind])
        .expect("the block");
    let _ = call(session, wimp::OPEN_WINDOW, &[0, BUFFER]);
    for _ in 0..rng.below(4) {
        draw_box(session, rng, window);
    }
    new
}

/// Window `window` updated where a small box of any colour is filled in it,
/// near the screen's foot so one on another happens.
fn draw_box(session: &mut Session, rng: &mut Prng, window: u32) {
    let small = |rng: &mut Prng, most: u32| rng.next_u32() % most;
    let (x0, y0) = (small(rng, 900), 136 + small(rng, 300));
    let (x1, y1) = (x0 + 1 + small(rng, 90), y0 + 1 + small(rng, 90));
    let block = [window, 0, 0xFFFF_0000, 0xFFFF, 0];
    session
        .kernel
        .os()
        .write_words(BUFFER, &block)
        .expect("the block");
    let begun = call(session, wimp::UPDATE_WINDOW, &[0, BUFFER]);
    let mut more = begun.map_or(0, |answer| answer.r[0]);
    for _ in 0..64 {
        if more == 0 {
            return;
        }
        let _ = call(session, wimp::SET_COLOUR, &[rng.next_u32() & 0x7F]);
        for (code, x, y) in [(4, x0, y0), (101, x1, y1)] {
            let _ = call(session, PLOT, &[code, x, y]);
        }
        let next = call(session, wimp::GET_RECTANGLE, &[0, BUFFER]);
        more = next.map_or(0, |answer| answer.r[0]);
    }
}

/// A drag's block, of `window` and of any type, its box and parent extreme and
/// what draws it `returning`.
fn drag_block(rng: &mut Prng, window: u32, returning: u32) -> Vec<u32> {
    let kind = match rng.below(8) {
        0 => rng.next_u32() & !0xF | 0xE,
        _ => u32::try_from(rng.below(16)).unwrap_or(0),
    };
    let mut block = vec![window, kind];
    block.extend(words(rng, 8));
    block.push(rng.next_u32());
    block.extend([returning, returning, [0, returning, u32::MAX][rng.below(3)]]);
    block
}

/// A SWI, its registers, and the block it is to find at `BUFFER`.
type Call = (u32, Vec<u32>, Vec<u32>);

/// A picture dragged: a sprite of [`with_sprites`] or one that is not there,
/// or what a SWI or `returning` draws, its box in a few pixels at times so
/// that it is drawn, and its limits extreme.
fn picture_drag(rng: &mut Prng, returning: u32) -> Call {
    let given = BUFFER + 32;
    let mut block = words(rng, 8);
    if rng.below(4) != 0 {
        let from = [0, 1].map(|_| rng.next_u32() % 1000);
        let size = [0, 1].map(|_| rng.next_u32() % 90);
        block[..4].copy_from_slice(&[from[0], from[1], from[0] + size[0], from[1] + size[1]]);
    }
    let flags = rng.next_u32() & 0x3_01FF;
    if rng.below(2) == 0 {
        let area = [sprites::AREA, 0, 1, sprites::AREA][rng.below(4)];
        let start = vec![flags, area, sprites::NAME_AT, BUFFER, BUFFER + 16];
        return (drag_a_sprite::START, start, block);
    }
    let renderer = if flags & 1 << 16 != 0 {
        returning
    } else {
        [PLOT, SPRITE_OP][rng.below(2)]
    };
    block.extend([sprite_op::BY_NAME | 0x22, sprites::AREA, sprites::NAME_AT]);
    block.extend(words(rng, 2));
    block.extend([8, 0, 0, 0, 0]);
    let start = vec![flags, renderer, given, BUFFER, BUFFER + 16];
    (drag_an_object::START, start, block)
}

/// One call on `window` and its icons, on the caret or drawing in it.
fn window_call(rng: &mut Prng, made: &[u32], window: u32) -> Call {
    match rng.below(12) {
        0 => {
            let icons = u32::try_from(rng.below(3)).unwrap_or(0);
            (
                wimp::CREATE_WINDOW,
                vec![0, BUFFER],
                window_block(rng, icons),
            )
        }
        1 => {
            let mut block = vec![window];
            block.extend(words(rng, 6));
            block.push([u32::MAX, u32::MAX - 1, window][rng.below(3)]);
            // Half the opens nest the window in another, its edges linked
            // to its parent's in any way.
            let registers = if rng.below(2) == 0 {
                vec![
                    0,
                    BUFFER,
                    common::TASK,
                    window_of(rng, made),
                    rng.next_u32(),
                ]
            } else {
                vec![0, BUFFER]
            };
            (wimp::OPEN_WINDOW, registers, block)
        }
        2 => {
            let mut block = vec![0];
            block.extend(words(rng, 4));
            (wimp::SET_EXTENT, vec![window, BUFFER], block)
        }
        3 => {
            let mut block = vec![window];
            block.extend(words(rng, 4));
            block.extend([rng.next_u32() & !0x100, 0, 0, 0]);
            (wimp::CREATE_ICON, vec![0, BUFFER], block)
        }
        4 => {
            let mut registers = vec![window, [u32::MAX, 0][rng.below(2)]];
            registers.extend(words(rng, 4));
            (wimp::SET_CARET_POSITION, registers, Vec::new())
        }
        5 => {
            let mut registers = vec![window];
            registers.extend(words(rng, 4));
            (wimp::FORCE_REDRAW, registers, Vec::new())
        }
        6 => {
            let mut registers = vec![window];
            registers.extend(words(rng, 6));
            (wimp::BLOCK_COPY, registers, Vec::new())
        }
        7 => {
            let mut registers = vec![1 + u32::try_from(rng.below(4)).unwrap_or(0), TEXT];
            registers.extend(words(rng, 4));
            if registers[0] == 4 {
                registers[2] = BUFFER;
                registers[3] = 64;
            }
            registers[0] |= [0, 1 << 31][rng.below(2)];
            (wimp::TEXT_OP, registers, Vec::new())
        }
        8 => {
            let mut block = words(rng, 4);
            block.extend([rng.next_u32() & !0x100, 0, 0, 0]);
            (wimp::PLOT_ICON, vec![0, BUFFER], block)
        }
        9 => (wimp::EXTEND, vec![11, window], Vec::new()),
        10 => {
            let mut registers = vec![window, 0];
            registers.extend(words(rng, 4));
            (wimp::RESIZE_ICON, registers, Vec::new())
        }
        _ => (
            [wimp::GET_WINDOW_STATE, wimp::GET_WINDOW_OUTLINE][rng.below(2)],
            vec![0, BUFFER],
            vec![window],
        ),
    }
}

/// One call a task makes with extreme coordinates: the window it made, if
/// it made one.
fn tasked_call(session: &mut Session, rng: &mut Prng, made: &[u32], returning: u32) -> Option<u32> {
    let window = window_of(rng, made);
    let (swi, registers, block): Call = match rng.below(20) {
        16 | 17 => return backdrop(session, rng, made),
        18 => {
            draw_box(session, rng, window);
            return None;
        }
        19 => {
            let palette = (0..20).map(|_| rng.next_u32() & 0xF0F0_F000).collect();
            (wimp::SET_PALETTE, vec![0, BUFFER], palette)
        }
        12 => {
            let tasked = [0, common::TASK][rng.below(2)];
            let registers = vec![0, BUFFER, tasked, rng.next_u32() & 3];
            (
                wimp::DRAG_BOX,
                registers,
                drag_block(rng, window, returning),
            )
        }
        13 => picture_drag(rng, returning),
        14 => {
            let stop = [
                (wimp::DRAG_BOX, vec![0, u32::MAX]),
                (drag_a_sprite::STOP, Vec::new()),
                (drag_an_object::STOP, Vec::new()),
            ];
            let (swi, registers) = stop[rng.below(stop.len())].clone();
            (swi, registers, Vec::new())
        }
        15 => (wimp::POLL, vec![common::NULLS_MASKED, BUFFER], Vec::new()),
        _ => window_call(rng, made, window),
    };
    {
        let mut os = session.kernel.os();
        if !block.is_empty() {
            os.write_words(BUFFER, &block).expect("the block");
        }
        os.write_terminated(TEXT, b"Text in a window", 0, 64)
            .expect("the text");
    }
    match call(session, swi, &registers) {
        Ok(answer) => (swi == wimp::CREATE_WINDOW).then_some(answer.r[0]),
        Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => None,
        Err(Fail::Unwind(unwind)) => panic!("{swi:#X} {registers:X?} unwound: {unwind:?}"),
    }
}

/// The desktop's view of every window and of the drag read as the worker
/// reads it, and the pointer put over one of them, or where the drag takes
/// it, at an extreme place.
fn desktop_read(session: &mut Session, rng: &mut Prng, made: &[u32]) {
    let mut os = session.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut shown = 0usize;
    let unit = 1 << os.desktop_screen().eig;
    let _ = (desktop.generation)(&mut os);
    let mut told = Vec::new();
    (desktop.windows)(&mut os, &mut |view| {
        shown += view.nested.len() + view.title.len() + usize::from(view.caret.is_some());
        let backdrop = is_backdrop(view.furniture);
        if backdrop {
            let [x0, y0, x1, y1] = view.visible;
            let [width, height] = view.pixels.map(u32::cast_signed);
            assert_eq!((x1 - x0, y1 - y0), (width * unit, height * unit));
            assert!(view.furniture == BACKDROP && view.caret.is_none() && view.nested.is_empty());
        }
        told.push((view.handle, view.pixels, backdrop));
    });
    let mut damaged = Vec::new();
    (desktop.damage)(&mut os, &mut |window, first, last| {
        damaged.push((window, first, last));
    });
    let mut line = Vec::new();
    for (window, first, last) in damaged {
        let Some(&(_, [width, height], backdrop)) =
            told.iter().find(|(shown, ..)| *shown == window)
        else {
            continue;
        };
        assert!(
            first <= last && last < height,
            "{first} to {last} of {height}"
        );
        let row = first + rng.next_u32() % (last - first + 1);
        (desktop.line)(&mut os, window, row, &mut line).expect("a row it has");
        assert_eq!(line.len(), width as usize);
        let carried = |&pixel: &u32| match pixel >> 24 {
            0 => !backdrop || pixel == 0,
            0xFF => backdrop,
            _ => false,
        };
        assert!(line.iter().all(carried), "{backdrop} {line:X?}");
    }
    (desktop.drag)(&mut os, &mut |view| {
        let carried = |place: i32| (-COORD_MOST..=COORD_MOST).contains(&place);
        let [left, top, right, bottom] = view.bounds;
        assert!(left <= right && top <= bottom, "{view:?}");
        let corners = view.corners.iter().flatten();
        let mut places = view.from.iter().chain(corners).chain(&view.bounds);
        assert!(places.all(|&place| carried(place)), "{view:?}");
        match view.look {
            DragLook::Band {
                within: Some([left, top, right, bottom]),
            } => assert!(
                left <= right
                    && top <= bottom
                    && [left, top, right, bottom].map(carried) == [true; 4],
                "{view:?}"
            ),
            DragLook::Picture { size, pixels } => {
                assert!(size
                    .iter()
                    .all(|side| (1..=DRAG_PICTURE_MOST).contains(side)));
                assert_eq!(pixels.len(), (size[0] * size[1] * 4) as usize);
                let (words, _) = pixels.as_chunks::<4>();
                let held = |&[b, g, r, a]: &[u8; 4]| b <= a && g <= a && r <= a;
                assert!(words.iter().all(held), "premultiplied");
            }
            DragLook::Band { within: None } | DragLook::Unseen => {}
        }
    });
    let window = window_of(rng, made);
    let (x, y) = (extreme(rng).cast_signed(), extreme(rng).cast_signed());
    let buttons = u32::try_from(rng.below(8)).unwrap_or(0);
    let event = if rng.below(2) == 0 {
        InputEvent::Over {
            window,
            x,
            y,
            buttons,
        }
    } else {
        InputEvent::Dragged {
            x,
            y,
            over: [
                Under::Nothing,
                Under::Window(window),
                Under::BarIcon(window),
            ][rng.below(3)],
            buttons,
        }
    };
    match (desktop.input)(&mut os, event) {
        Ok(()) | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => {}
        Err(Fail::Unwind(unwind)) => panic!("the pointer over a window unwound: {unwind:?}"),
    }
    let _ = shown;
}

fn tasked_run(rng: &mut Prng) {
    let mut session = fresh(rng);
    let returning = returning(&mut session);
    common::initialise(&mut session, "Hostile", None);
    if rng.below(4) != 0 {
        // Small, so a run draws on windows that cover it as often as not.
        let bar = [0, 34, 67][rng.below(3)];
        session.kernel.os().set_desktop_screen(DesktopScreen {
            width: 640,
            height: 480 + bar,
            bar,
            eig: u32::from(rng.next_u8() % 3),
            ..DesktopScreen::REFERENCE
        });
    }
    with_sprites(&mut session);
    let name = [&b"one"[..], b"two", b"four", b"eight", b"none"][rng.below(5)];
    sprites::named(&mut session, name);
    let mut made = Vec::new();
    for _ in 0..CALLS {
        if let Some(handle) = tasked_call(&mut session, rng, &made, returning) {
            made.push(handle);
        }
        desktop_read(&mut session, rng, &made);
        answering(&mut session);
    }
}

#[test]
fn hostile_window_geometry_from_a_task_is_answered_as_values() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "hostile_window_geometry_from_a_task_is_answered_as_values",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        tasked_run(&mut rng);
        runs += 1;
    }
}

#[test]
fn hostile_window_manager_calls_are_answered_as_values_and_give_their_rma_back() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "hostile_window_manager_calls_are_answered_as_values_and_give_their_rma_back",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut runs = 0u64;
    loop {
        match deadline {
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            None if runs >= SMOKE_RUNS => break,
            _ => {}
        }
        run(&mut rng);
        runs += 1;
    }
}
