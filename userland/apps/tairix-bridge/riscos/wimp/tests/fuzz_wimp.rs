//! Deterministic fuzz harness for the Window Manager: every SWI of its chunk
//! and those past it with hostile registers, `*WimpSlot`, `*Pointer` and
//! `*IconSprites` on hostile tails, the last over sprite files whole, salted,
//! noise and of no sprite, and mode changes between them, so the arrow is set
//! into screens of every eigen factor. A filter it registers is no routine or
//! one that returns at once: a hostile routine would run whatever it points
//! at, as RISC OS runs it, and could never return.
//!
//! A task also drives windows, icons, the caret, redraw and `Wimp_TextOp`
//! with coordinates at and past every bound a word holds, the desktop's view
//! of its windows and the pointer over them read as the worker reads them
//! after each call.
//!
//! The invariants, checked after every call:
//!
//! * nothing panics, and every refusal is a value, a pointer off memory
//!   aborting as it does on RISC OS;
//! * a mode change is refused only for the screen memory it cannot take
//!   from a slot grown over the free pool;
//! * `Wimp_SlotSize` still answers: the current slot the space below the
//!   memory limit, the next a whole number of pages;
//! * the module, re-initialised after a run, holds none of the RMA it took,
//!   its RAM pool's included, however often merges moved it.

mod common;

use common::MODULES;

use tairix_fscopy::fixture::Tree;
use tairix_fuzzseed::Prng;
use tairix_riscos_filing::session::{command, session, Session, Setup, DISC, SLOT_BYTES};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::memory::AreaError;
use tairix_riscos_kernel::os::{Fail, Regs, Unwind};
use tairix_riscos_kernel::swi::os::{GET_ENV, WRITE_C};
use tairix_riscos_kernel::swi::{chunk, wimp, X};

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

fn run(rng: &mut Prng) {
    let mut session = fresh(rng);
    let returning = session.kernel.os().rma_claim(4).expect("room");
    session
        .kernel
        .os()
        .write_word(returning, MOV_PC_R14)
        .expect("a routine that returns");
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

/// One call a task makes with extreme coordinates: the window it made, if
/// it made one.
fn tasked_call(session: &mut Session, rng: &mut Prng, made: &[u32]) -> Option<u32> {
    let window = window_of(rng, made);
    let (swi, registers, block): (u32, Vec<u32>, Vec<u32>) = match rng.below(12) {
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

/// The desktop's view of every window read as the worker reads it, and the
/// pointer put over one of them at an extreme place.
fn desktop_read(session: &mut Session, rng: &mut Prng, made: &[u32]) {
    let mut os = session.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    let mut shown = 0usize;
    (desktop.windows)(&mut os, &mut |view| {
        shown += view.nested.len() + view.title.len() + usize::from(view.caret.is_some());
    });
    let event = InputEvent::Over {
        window: window_of(rng, made),
        x: extreme(rng).cast_signed(),
        y: extreme(rng).cast_signed(),
        buttons: u32::try_from(rng.below(8)).unwrap_or(0),
    };
    match (desktop.input)(&mut os, event) {
        Ok(()) | Err(Fail::Error(_) | Fail::Unwind(Unwind::Transfer | Unwind::Abort(_))) => {}
        Err(Fail::Unwind(unwind)) => panic!("the pointer over a window unwound: {unwind:?}"),
    }
    let _ = shown;
}

fn tasked_run(rng: &mut Prng) {
    let mut session = fresh(rng);
    common::initialise(&mut session, "Hostile", None);
    let mut made = Vec::new();
    for _ in 0..CALLS {
        if let Some(handle) = tasked_call(&mut session, rng, &made) {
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
