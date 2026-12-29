//! What the Window Manager's tests share: a session with its modules, SWIs
//! the host performs, and a task of the host's own.

#![allow(dead_code, reason = "each test crate uses its own part")]

pub mod dragging;

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::LazyLock;

use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{
    application_slot, command, modules_with, session, Session, Setup, SLOT_BYTES,
};
use tairix_riscos_kernel::desktop::error_box::ErrorBox;
use tairix_riscos_kernel::desktop::wimp::reason::REDRAW_WINDOW_REQUEST;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Fail, Os, Outcome, Regs, Unwind};
use tairix_riscos_kernel::swi::os::DYNAMIC_AREA;
use tairix_riscos_kernel::swi::{wimp, X};

/// FileSwitch's modules, the VDU drivers', the Window Manager and BASIC.
pub static MODULES: LazyLock<Vec<&'static Builtin>> = LazyLock::new(|| {
    modules_with(&[
        &tairix_riscos_vdu::MODULES,
        &tairix_riscos_wimp::MODULES,
        &tairix_riscos_basic::MODULES,
    ])
});

/// `program` run in BASIC in the current context for at most `budget`
/// instructions, until it ends or waits.
pub fn basic(s: &mut Session, program: &str, budget: u64) -> Outcome {
    let text = format!("{program}\n");
    let length = u32::try_from(text.len()).expect("short");
    let mut os = s.kernel.os();
    let at = os.rma_claim(length).expect("room for the program");
    os.write_bytes(at, text.as_bytes()).expect("written");
    let line = format!("BASIC -quit @{at:08X},{:08X}", at + length);
    let entered = command(&mut os, &line);
    assert!(
        matches!(entered, Err(Fail::Unwind(Unwind::Transfer))),
        "{entered:?}"
    );
    s.run(budget)
}

/// FileSwitch's modules, the VDU drivers', the Window Manager and the Font
/// Manager.
pub static FONT_MODULES: LazyLock<Vec<&'static Builtin>> = LazyLock::new(|| {
    modules_with(&[
        &tairix_riscos_vdu::MODULES,
        &tairix_riscos_wimp::MODULES,
        &tairix_riscos_font::MODULES,
    ])
});

pub use tairix_riscos_kernel::desktop::wimp::TASK;
pub const VERSION: u32 = 587;
pub const BLOCK: u32 = 0x9000;
pub const NAME: u32 = 0x9300;
pub const LIST: u32 = 0x9400;
pub const NULLS_MASKED: u32 = 1;
/// More sends than the Wimp's queue takes from a task that never polls.
pub const SENDS_MOST: usize = 100_000;
/// The refusal of a call made where it cannot be: also what a poll the
/// host performs gives where the task would have to wait.
pub const NOT_HERE: u32 = 0x281;

pub fn wimp_session() -> Session {
    session_of(&MODULES, None)
}

/// A task's session of [`MODULES`] and `disc`, on the probed machine's
/// screen, 640 by 480 at two OS units a pixel, which the Wimp keeps to from
/// the task's first poll.
pub fn bar_session_of(disc: Option<&Tree>) -> Session {
    let mut s = session_of(&MODULES, disc);
    initialise(&mut s, "Probe", Some(&[]));
    s.kernel
        .os()
        .set_desktop_screen(tairix_riscos_kernel::desktop::DesktopScreen {
            width: 640,
            height: 480,
            ..tairix_riscos_kernel::desktop::DesktopScreen::REFERENCE
        });
    drained_with(&mut s, NULLS_MASKED);
    s
}

/// [`bar_session_of`] with no disc.
pub fn bar_session() -> Session {
    bar_session_of(None)
}

/// An icon of `flags` and `data` made on the bar at `window`, its box
/// `width` by `height` OS units: its number.
pub fn bar_icon(s: &mut Session, window: u32, flags: u32, data: [u32; 3], size: (i32, i32)) -> u32 {
    let mut words = vec![window, 0, 0];
    words.extend([size.0, size.1].map(i32::cast_unsigned));
    words.push(flags);
    words.extend(data);
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    swi(s, wimp::CREATE_ICON, &[0, BLOCK]).expect("made").r[0]
}

/// A click of `button` on icon `icon` from its slot on the bar.
pub fn bar_click(s: &mut Session, icon: u32, button: u32) {
    input(s, InputEvent::BarClick { icon, button });
}

/// A session of `modules` with the VDU drivers, and `disc` as its HostFS
/// disc where it is given one.
pub fn session_of(modules: &'static [&'static Builtin], disc: Option<&Tree>) -> Session {
    session(&Setup {
        vdu: Some(tairix_riscos_vdu::DRIVERS),
        modules,
        bytes: SLOT_BYTES,
        keys: &[],
        disc,
    })
}

/// A session of [`FONT_MODULES`] with `disc` as its HostFS disc where it is
/// given one, its font service answering every face.
pub fn font_session(disc: Option<&Tree>) -> Session {
    let s = session_of(&FONT_MODULES, disc);
    s.serve_fonts(Box::new(tairix_riscos_font::build::square_faces));
    s
}

/// Where [`found`] writes the name it finds.
const FONT_NAME: u32 = 0xA100;

/// The handle `Font_FindFont` answers for `name` at twelve points each way.
pub fn found(s: &mut Session, name: &[u8]) -> u32 {
    s.kernel
        .os()
        .write_terminated(FONT_NAME, name, 0, 32)
        .expect("the name");
    swi(
        s,
        tairix_riscos_kernel::swi::font::FIND_FONT,
        &[0, FONT_NAME, 192, 192, 0, 0],
    )
    .expect("found")
    .r[0]
}

/// The boxes the desktop was asked to show, each answered by `answer`.
pub fn answering(s: &Session, answer: u8) -> Rc<RefCell<Vec<ErrorBox>>> {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let kept = Rc::clone(&asked);
    s.serve_desktop(Box::new(move |request, reply| {
        kept.borrow_mut()
            .push(ErrorBox::decode(request).expect("a box"));
        reply.push(answer);
        true
    }));
    asked
}

/// An error block's number and text.
pub fn refusal(os: &mut Os<'_>, block: u32) -> (u32, String) {
    let number = os.read_word(block).expect("its number");
    let (text, _) = os.read_until(block + 4, 256, |b| b == 0).expect("its text");
    (number, String::from_utf8_lossy(&text).into_owned())
}

/// SWI `number` with R0 onwards `low`, performed by the host: the registers
/// it leaves, or its refusal.
pub fn swi(s: &mut Session, number: u32, low: &[u32]) -> Result<Regs, (u32, String)> {
    let mut regs = Regs::default();
    regs.r[..low.len()].copy_from_slice(low);
    let mut os = s.kernel.os();
    match os.perform(X | number, &mut regs) {
        Ok(()) => Ok(regs),
        Err(Fail::Error(block)) => Err(refusal(&mut os, block)),
        Err(other) => panic!("SWI {number:#X}: {other:?}"),
    }
}

/// The bytes of the RMA in use, the message files MessageTrans keeps aside
/// apart: they are loaded as first used, which no module's own claims are.
pub fn rma_used(s: &mut Session) -> u32 {
    use tairix_riscos_kernel::swi::os::{MODULE, READ_DYNAMIC_AREA};
    let free = swi(s, MODULE, &[5]).expect("described").r[3];
    let size = swi(s, READ_DYNAMIC_AREA, &[1]).expect("the RMA").r[1];
    let files = s.kernel.os().message_files().expect("the files");
    size - free - files.iter().map(|&(_, bytes)| bytes).sum::<u32>()
}

/// [`swi`], its refusal's number alone.
pub fn swi_number(s: &mut Session, number: u32, low: &[u32]) -> Result<Regs, u32> {
    swi(s, number, low).map_err(|(number, _)| number)
}

/// The slot the next application is given until one is set.
pub const FIRST_NEXT: u32 = 0x10_0000;

/// The memory limit, as `OS_GetEnv` gives it.
pub fn memory_limit(s: &mut Session) -> u32 {
    swi(s, tairix_riscos_kernel::swi::os::GET_ENV, &[])
        .expect("the environment")
        .r[1]
}

/// What `Wimp_SlotSize` answers asked for `current` and `next`, each
/// `u32::MAX` to leave it: the current slot, the next and the free pool.
pub fn slot_size(s: &mut Session, current: u32, next: u32) -> [u32; 3] {
    let regs = swi(s, wimp::SLOT_SIZE, &[current, next]).expect("answered");
    [regs.r[0], regs.r[1], regs.r[2]]
}

/// [`slot_size`] with nothing asked.
pub fn slots(s: &mut Session) -> [u32; 3] {
    slot_size(s, u32::MAX, u32::MAX)
}

/// A task of the host's context named `name` taking `list`'s messages, R3 0
/// for none: its handle.
pub fn initialise(s: &mut Session, name: &str, list: Option<&[u32]>) -> u32 {
    let mut os = s.kernel.os();
    os.write_terminated(NAME, name.as_bytes(), 0, 64)
        .expect("the name");
    let r3 = list.map_or(0, |numbers| {
        let mut words = numbers.to_vec();
        words.push(0);
        os.write_words(LIST, &words).expect("the list");
        LIST
    });
    let regs = swi(s, wimp::INITIALISE, &[310, TASK, NAME, r3]).expect("a task");
    assert_eq!(regs.r[0], VERSION);
    regs.r[1]
}

/// The first eight words of the block at [`BLOCK`].
pub fn block(s: &mut Session) -> [u32; 8] {
    let mut words = [0; 8];
    s.kernel
        .os()
        .read_words(BLOCK, &mut words)
        .expect("the block");
    words
}

/// What a poll with `mask` gives at once: its reason and the block's first
/// words; [`NOT_HERE`] where the task would have to wait for it.
pub fn poll(s: &mut Session, mask: u32) -> Result<(u32, [u32; 8]), u32> {
    let regs = swi_number(s, wimp::POLL, &[mask, BLOCK])?;
    Ok((regs.r[0], block(s)))
}

/// Another program's context made current and shown the desktop.
pub fn launched(s: &mut Session) {
    s.kernel.os().launch_context().expect("another context");
    application_slot(&mut s.kernel, SLOT_BYTES);
    s.kernel.os().show_desktop().expect("shown");
}

/// The reasons and first words of everything a poll with `mask` gives before
/// it would have to wait.
pub fn drained_with(s: &mut Session, mask: u32) -> Vec<(u32, [u32; 8])> {
    let mut given = Vec::new();
    loop {
        match poll(s, mask) {
            Ok(event) => given.push(event),
            Err(NOT_HERE) => return given,
            Err(other) => panic!("polled: {other:#X}"),
        }
    }
}

/// Everything the task is given before it would wait, each redraw it is
/// asked for done as it comes and left out.
pub fn drain(s: &mut Session) -> Vec<(u32, [u32; 8])> {
    let mut given = Vec::new();
    loop {
        match poll(s, NULLS_MASKED) {
            Ok((REDRAW_WINDOW_REQUEST, words)) => redraw(s, words[0]),
            Ok(event) => given.push(event),
            Err(NOT_HERE) => return given,
            Err(other) => panic!("polled: {other:#X}"),
        }
    }
}

/// A window as a test makes one, black on white or on the Wimp colour it
/// names, titled `Probe`.
pub struct Window {
    pub visible: [i32; 4],
    pub extent: [i32; 4],
    pub flags: u32,
    /// Its work area's button type.
    pub kind: u32,
    /// Its work area's background colour.
    pub ground: u8,
}

impl Window {
    /// It made and not yet open: its handle.
    pub fn create(&self, s: &mut Session) -> u32 {
        let mut words = self.visible.map(i32::cast_unsigned).to_vec();
        words.extend([0, 0, u32::MAX, self.flags]);
        words.extend([[7, 2, 7, self.ground], [3, 1, 12, 0]].map(u32::from_le_bytes));
        words.extend(self.extent.map(i32::cast_unsigned));
        words.extend([0x19, self.kind << 12, 1, 0]);
        words.extend([*b"Prob", *b"e\0\0\0", [0; 4]].map(u32::from_le_bytes));
        words.push(0);
        s.kernel
            .os()
            .write_words(dragging::DEFINITION, &words)
            .expect("the block");
        swi(s, wimp::CREATE_WINDOW, &[0, dragging::DEFINITION])
            .expect("made")
            .r[0]
    }
}

/// Window `handle` opened at `visible`, unscrolled, behind `behind`.
pub fn open(s: &mut Session, handle: u32, visible: [i32; 4], behind: u32) {
    let mut words = vec![handle];
    words.extend(visible.map(i32::cast_unsigned));
    words.extend([0, 0, behind]);
    s.kernel.os().write_words(BLOCK, &words).expect("the block");
    swi(s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
}

/// Window `handle` drawn again, nothing of the task's in it.
pub fn redraw(s: &mut Session, handle: u32) {
    s.kernel.os().write_word(BLOCK, handle).expect("the handle");
    let mut more = swi(s, wimp::REDRAW_WINDOW, &[0, BLOCK]).expect("begun").r[0];
    while more != 0 {
        more = swi(s, wimp::GET_RECTANGLE, &[0, BLOCK]).expect("next").r[0];
    }
}

/// The assembler text of a logger at `C%`: routines `f1` to `f{count}`, each
/// logging its number then R0 to R10 as twelve words, at most sixty, after
/// the count at `C%`, which each is to be entered with in R12.
pub fn logger(count: u32) -> String {
    let mut text = String::from(
        "SYS\"OS_Module\",6,,,4096 TO ,,C%:!C%=0\nFOR pass%=0 TO 2 STEP 2:P%=C%+3072:[OPT pass%\n",
    );
    for n in 1..=count {
        let _ = writeln!(text, ".f{n} STMFD R13!,{{R0-R11,R14}}:MOV R11,#{n}:B log");
    }
    text.push_str(
        "\
.log LDR R10,[R12]:CMP R10,#60:BHS out
ADD R10,R10,R10,LSL #1:ADD R10,R12,R10,LSL #4:ADD R10,R10,#4
STR R11,[R10]:LDMIA R13,{R0-R9}:STMIB R10,{R0-R9}:LDR R0,[R13,#40]:STR R0,[R10,#44]
LDR R0,[R12]:ADD R0,R0,#1:STR R0,[R12]
.out LDMFD R13!,{R0-R11,PC}
]:NEXT
",
    );
    text
}

/// What a [`logger`] at `at` logged: each call's number, then R0 to R10.
pub fn logged(s: &mut Session, at: u32) -> Vec<[u32; 12]> {
    let mut os = s.kernel.os();
    let count = os.read_word(at).expect("the count");
    (0..count)
        .map(|n| {
            let mut call = [0; 12];
            os.read_words(at + 4 + 48 * n, &mut call).expect("a call");
            call
        })
        .collect()
}

/// What the user does, given the Wimp as the desktop gives it.
pub fn input(s: &mut Session, event: InputEvent) {
    let mut os = s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Window Manager");
    (desktop.input)(&mut os, event).expect("taken");
}

/// The surface the Wimp holds window `handle`'s work area in, the only
/// window open: its base, and its pixels across and down.
pub fn surface(s: &mut Session) -> (u32, u32, u32) {
    let mut found = None;
    let mut area = u32::MAX;
    loop {
        area = swi(s, DYNAMIC_AREA, &[3, area]).expect("enumerated").r[1];
        if area == u32::MAX {
            break;
        }
        let info = swi(s, DYNAMIC_AREA, &[2, area]).expect("read");
        let (title, _) = s
            .kernel
            .os()
            .read_until(info.r[8], 32, |b| b == 0)
            .expect("its title");
        if title == b"Wimp window" {
            assert!(found.is_none(), "one window's surface");
            found = Some(info.r[3]);
        }
    }
    let base = found.expect("a surface");
    let mut sprite = [0; 7];
    s.kernel
        .os()
        .read_words(base + 16, &mut sprite)
        .expect("its sprite");
    (base, sprite[4] + 1, sprite[5] + 1)
}

/// The pixel at `x` across and `y` down the only window's surface, &BBGGRR.
pub fn pixel(s: &mut Session, x: u32, y: u32) -> u32 {
    let (base, width, _) = surface(s);
    let pixel = s
        .kernel
        .os()
        .read_word(base + 16 + 44 + 4 * (y * width + x))
        .expect("a pixel");
    // Above its colour lies the number a paletted desktop knows it by.
    pixel & 0xFF_FFFF
}

/// A user sprite area of sprites with no palette, the Wimp plotting them.
pub mod sprites {
    use super::{swi, Session};
    use tairix_riscos_kernel::swi::os::SPRITE_OP;
    use tairix_riscos_kernel::swi::wimp;

    pub const AREA: u32 = 0xC000;
    const AREA_BYTES: u32 = 0x4000;
    pub const NAME_AT: u32 = 0xBF00;
    pub const SCALE_AT: u32 = 0xBE00;
    pub const TABLE_AT: u32 = 0xBC00;
    /// What the table is cleared to, so its end shows.
    pub const CLEARED: u8 = 0xEE;

    /// An area at [`AREA`] holding `one`, `two`, `four` and `eight`, eight
    /// pixels each way, in modes 0, 8, 12 and 15.
    pub fn with_sprites(s: &mut Session) {
        s.kernel
            .os()
            .write_words(AREA, &[AREA_BYTES, 0, 16, 16])
            .expect("the area's header");
        for (name, mode) in [(&b"one"[..], 0), (b"two", 8), (b"four", 12), (b"eight", 15)] {
            named(s, name);
            swi(s, SPRITE_OP, &[0x10F, AREA, NAME_AT, 0, 8, 8, mode]).expect("made");
        }
    }

    /// `name` at [`NAME_AT`].
    pub fn named(s: &mut Session, name: &[u8]) {
        s.kernel
            .os()
            .write_terminated(NAME_AT, name, 0, 12)
            .expect("the name");
    }

    /// `Wimp_ReadPixTrans` of sprite `name`: the scale factors and the
    /// table's first `count` bytes and the one after them.
    pub fn pix_trans(s: &mut Session, name: &[u8], count: usize) -> ([u32; 4], Vec<u8>) {
        named(s, name);
        s.kernel
            .os()
            .write_bytes(TABLE_AT, &[CLEARED; 257])
            .expect("cleared");
        swi(
            s,
            wimp::READ_PIX_TRANS,
            &[0x100, AREA, NAME_AT, 0, 0, 0, SCALE_AT, TABLE_AT],
        )
        .expect("read");
        let mut scale = [0; 4];
        s.kernel
            .os()
            .read_words(SCALE_AT, &mut scale)
            .expect("read");
        let table = s.kernel.os().read_vec(TABLE_AT, count + 1).expect("read");
        (scale, table)
    }
}

/// Template files made here, as the PRM lays them out.
pub mod template {
    /// A pointer to no indirected item.
    pub const NONE: u32 = u32::MAX;

    /// A window block of the title and `icons` given.
    pub fn window(title_flags: u32, title: [u32; 3], icons: &[[u32; 8]]) -> Vec<u8> {
        let mut words: Vec<u32> = vec![
            100,
            100,
            500,
            400,
            0,
            0,
            NONE,
            0xFF00_0002,
            u32::from_le_bytes([7, 2, 7, 1]),
            u32::from_le_bytes([3, 1, 12, 0]),
            0,
            (-1000i32).cast_unsigned(),
            1000,
            0,
            title_flags,
            0x3000,
            1,
            0,
            title[0],
            title[1],
            title[2],
            u32::try_from(icons.len()).expect("a count"),
        ];
        words.extend(icons.iter().flatten());
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// A twelve-byte name, ended by a carriage return.
    pub fn named(name: &[u8]) -> [u8; 12] {
        let mut bytes = [0; 12];
        bytes[..name.len()].copy_from_slice(name);
        bytes[name.len()] = 13;
        bytes
    }

    pub fn title(text: &[u8]) -> [u32; 3] {
        let bytes = named(text);
        [0, 1, 2].map(|n| u32::from_le_bytes(bytes[4 * n..4 * n + 4].try_into().expect("a word")))
    }

    /// A template file of `entries` — each a name, a type and its data — and a
    /// font table of `fonts`.
    pub fn template(entries: &[(&[u8], u32, Vec<u8>)], fonts: &[&[u8]]) -> Vec<u8> {
        let index_end = 16 + 24 * entries.len() + 4;
        let mut file = vec![0u8; index_end];
        let mut at = index_end;
        for (n, (name, kind, data)) in entries.iter().enumerate() {
            let entry = 16 + 24 * n;
            file[entry..entry + 4]
                .copy_from_slice(&u32::try_from(at).expect("a place").to_le_bytes());
            file[entry + 4..entry + 8]
                .copy_from_slice(&u32::try_from(data.len()).expect("a size").to_le_bytes());
            file[entry + 8..entry + 12].copy_from_slice(&kind.to_le_bytes());
            file[entry + 12..entry + 24].copy_from_slice(&named(name));
            at += data.len();
        }
        for (_, _, data) in entries {
            file.extend_from_slice(data);
        }
        let table = u32::try_from(file.len()).expect("a place");
        file[..4].copy_from_slice(&if fonts.is_empty() { NONE } else { table }.to_le_bytes());
        for name in fonts {
            let mut font = vec![0u8; 48];
            font[..4].copy_from_slice(&(12u32 * 16).to_le_bytes());
            font[4..8].copy_from_slice(&(12u32 * 16).to_le_bytes());
            font[8..8 + name.len()].copy_from_slice(name);
            font[8 + name.len()] = 13;
            file.extend_from_slice(&font);
        }
        file
    }

    /// The first probe's file: `main`, `info` and `mainx`; `info` an indirected
    /// title and two icons, the second in font 1.
    pub fn probed() -> Vec<u8> {
        let main = window(0x0700_0019, title(b"Main"), &[]);
        let mainx = window(0x0700_0019, title(b"Mainx"), &[]);
        let (validation, text, heading, font_text) = (152u32, 156u32, 172u32, 192u32);
        let icons = [
            [
                10,
                (-60i32).cast_unsigned(),
                200,
                (-20i32).cast_unsigned(),
                0x0700_3119,
                text,
                validation,
                16,
            ],
            [
                10,
                (-110i32).cast_unsigned(),
                200,
                (-70i32).cast_unsigned(),
                0x0100_0159,
                font_text,
                NONE,
                8,
            ],
        ];
        let mut info = window(0x0700_0119, [heading, NONE, 20], &icons);
        let mut data = vec![0u8; 48];
        data[0..3].copy_from_slice(b"R2\r");
        data[4..10].copy_from_slice(b"Hello\r");
        data[20..32].copy_from_slice(b"Information\r");
        data[40..45].copy_from_slice(b"Font\r");
        info.extend_from_slice(&data);
        template(
            &[(b"main", 1, main), (b"info", 1, info), (b"mainx", 1, mainx)],
            &[b"Trinity.Medium"],
        )
    }
}
