//! MessageTrans's tests: files opened in place and in buffers, lookups with
//! their defaults and the global file, the error buffers, enumeration,
//! menus, and files following ResourceFS's changes. The helpers here serve
//! ResourceFS's tests too.

use alloc::vec::Vec;

use tairix_riscos_arm::psr;

use super::{
    flag, CLOSE_FILE, COPY_ERROR, DICTIONARY, ENUMERATE_TOKENS, ERROR_LOOKUP, FAST, FILE_INFO,
    GS_LOOKUP, LOOKUP, MAKE_MENUS, OPEN_FILE,
};
use crate::filing::filetype;
use crate::filing::fs::{attribute, stamp};
use crate::memory::layout::RISC_OS_5;
use crate::memory::Bits;
use crate::resourcefs::{DEREGISTER_FILES, REGISTER_FILES};
use crate::swi::X;
use crate::testkit::{with_application, Session, DATA};

/// Where a test's file block, descriptor, buffers and names go.
pub(crate) const BLOCK: u32 = DATA + 0x1000;
const DESCRIPTOR: u32 = DATA + 0x600;
const BUFFER: u32 = DATA + 0x100;
const NAME: u32 = DATA + 0x400;
const TOKEN: u32 = DATA + 0x500;

/// A session with an application slot.
pub(crate) fn session() -> Session {
    with_application(&RISC_OS_5, Bits::Bit32)
}

/// `SWI number` with `registers`: its registers, or its error's number and
/// text.
pub(crate) fn swi(
    s: &mut Session,
    number: u32,
    registers: [u32; 13],
) -> Result<crate::os::Regs, (u32, Vec<u8>)> {
    let (regs, _) = s.user_swi(X | number, registers);
    if regs.flag(psr::V) {
        let number = s.peek(regs.r[0]);
        Err((number, s.error_text(regs.r[0])))
    } else {
        Ok(regs)
    }
}

/// A ResourceFS block of `files`, each a name below `$` and its text.
pub(crate) fn block(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, data) in files {
        let name_room = (name.len() + 1).next_multiple_of(4);
        let data_room = data.len().next_multiple_of(4);
        let entry = 20 + name_room + 4 + data_room;
        let length = crate::os::len32(data.len());
        let load = stamp::typed(filetype::TEXT, 0);
        let attributes = attribute::OWNER_READ | attribute::OWNER_WRITE;
        for word in [crate::os::len32(entry), load, 0, length, attributes] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(name.as_bytes());
        bytes.resize(bytes.len() + name_room - name.len(), 0);
        bytes.extend_from_slice(&(length + 4).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len() + data_room - data.len(), 0);
    }
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

/// Registers `files` as a block at `at`.
pub(crate) fn register(s: &mut Session, at: u32, files: &[(&str, &[u8])]) {
    s.write(at, &block(files));
    swi(s, REGISTER_FILES, [at, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).expect("registered");
}

/// A test's file in ResourceFS: tokens enough to be indexed.
const FILE: &[u8] = b"# A test file\n\
    Hello:Hello, %0!\n\
    Err?:Wild\n\
    Err7:Exact\n\
    One/Two:Either\n\
    Alone\n\
    Shared:Both\n\
    Plain:Just text\n\
    Menu:Menu\n\
    Item1:First\n\
    Item2:A longer second\n\
    Title:T\n";

/// Opens `name` through the test's descriptor, held by MessageTrans.
fn open(s: &mut Session, name: &str) -> Result<crate::os::Regs, (u32, Vec<u8>)> {
    let mut text = name.as_bytes().to_vec();
    text.push(0);
    s.write(NAME, &text);
    swi(
        s,
        OPEN_FILE,
        [DESCRIPTOR, NAME, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
}

/// `token`'s value in the test's descriptor, expanded with `parameter`.
fn looked_up(
    s: &mut Session,
    descriptor: u32,
    token: &str,
    parameter: Option<&str>,
) -> Result<Vec<u8>, (u32, Vec<u8>)> {
    let mut text = token.as_bytes().to_vec();
    text.push(0);
    s.write(TOKEN, &text);
    let r4 = match parameter {
        Some(p) => {
            let mut p = p.as_bytes().to_vec();
            p.push(0);
            s.write(TOKEN + 0x80, &p);
            TOKEN + 0x80
        }
        None => 0,
    };
    let regs = swi(
        s,
        LOOKUP,
        [descriptor, TOKEN, BUFFER, 64, r4, 0, 0, 0, 0, 0, 0, 0, 0],
    )?;
    Ok(s.read(regs.r[2], regs.r[3] as usize))
}

fn with_file() -> Session {
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", FILE)]);
    open(&mut s, "Resources:$.Test.Messages").expect("opened");
    s
}

#[test]
fn the_files_held_open_are_listed_with_the_rma_each_holds() {
    let mut s = session();
    let listed = |s: &mut Session| s.kernel.os().message_files().expect("listed");
    let before = listed(&mut s);
    register(&mut s, BLOCK, &[("Test.Messages", FILE)]);
    open(&mut s, "Resources:$.Test.Messages").expect("opened");
    let after = listed(&mut s);
    assert_eq!(after.len(), before.len() + 1);
    let (name, bytes) = &after[0];
    assert_eq!(
        name.as_slice(),
        b"Resources:$.Test.Messages",
        "the newest first"
    );
    let descriptor = s.peek(DESCRIPTOR + 8);
    let block = s
        .kernel
        .os()
        .heap_block_size(crate::kheap::KernelHeap::Rma, descriptor);
    assert_eq!(
        Some(*bytes),
        block,
        "its descriptor's block, its text in place"
    );
    swi(
        &mut s,
        CLOSE_FILE,
        [DESCRIPTOR, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("closed");
    assert_eq!(listed(&mut s), before);
}

#[test]
fn a_file_in_resourcefs_is_held_in_place() {
    let mut s = with_file();
    assert_eq!(s.peek(DESCRIPTOR), FAST);
    assert_ne!(s.peek(DESCRIPTOR + 4) & flag::PROXY, 0);
    let held = s.peek(DESCRIPTOR + 8);
    assert_eq!(
        s.peek(held + 4) & flag::IN_PLACE,
        flag::IN_PLACE,
        "used in place"
    );
    s.write(TOKEN, b"Plain\0");
    let regs = swi(
        &mut s,
        LOOKUP,
        [DESCRIPTOR, TOKEN, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found");
    assert!(
        (BLOCK..BLOCK + 0x400).contains(&regs.r[2]),
        "the value in the file itself"
    );
    assert_eq!(s.read(regs.r[2], regs.r[3] as usize), b"Just text");
    assert_eq!(regs.r[1], TOKEN + 5, "R1 past the token");
}

/// A caller leaves what it likes in the registers of parameters its message
/// has no place for, as `StrongED` does.
#[test]
fn only_the_parameters_a_value_has_a_place_for_are_read() {
    /// Where nothing is.
    const NOWHERE: u32 = 0xFFFF_8000;
    let mut s = with_file();
    s.write(TOKEN + 0x80, b"world\0");
    for number in [LOOKUP, GS_LOOKUP] {
        for (token, r4, text) in [
            (&b"Plain\0"[..], NOWHERE, &b"Just text"[..]),
            (b"Hello\0", TOKEN + 0x80, b"Hello, world!"),
        ] {
            s.write(TOKEN, token);
            let regs = swi(
                &mut s,
                number,
                [
                    DESCRIPTOR, TOKEN, BUFFER, 64, r4, NOWHERE, NOWHERE, NOWHERE, 0, 0, 0, 0, 0,
                ],
            )
            .expect("found");
            assert_eq!(s.read(BUFFER, regs.r[3] as usize), text);
        }
    }
}

#[test]
fn a_value_is_expanded_with_its_parameters() {
    let mut s = with_file();
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Hello", Some("world")),
        Ok(b"Hello, world!".to_vec())
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Hello", None),
        Ok(b"Hello, %0!".to_vec()),
        "a parameter not given is kept"
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Two", None),
        Ok(b"Either".to_vec())
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Alone", None),
        Ok(b"Both".to_vec())
    );
}

#[test]
fn an_indexed_file_finds_an_exact_token_before_an_earlier_wildcard() {
    let mut s = with_file();
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Err7", None),
        Ok(b"Exact".to_vec())
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Err8", None),
        Ok(b"Wild".to_vec())
    );
    s.write(DESCRIPTOR + 0x40, &[0; 32]);
    swi(
        &mut s,
        OPEN_FILE,
        [
            DESCRIPTOR + 0x40,
            NAME,
            0,
            u32::from_le_bytes(*b"SLOW"),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    )
    .expect("opened");
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR + 0x40, "Err7", None),
        Ok(b"Wild".to_vec()),
        "a walk finds the first"
    );
}

#[test]
fn a_default_answers_where_the_file_has_no_value_and_the_global_file_is_not_asked() {
    let mut s = with_file();
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Nowhere:Its default", None),
        Ok(b"Its default".to_vec())
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "BufOFlo:Mine", None),
        Ok(b"Mine".to_vec())
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "BufOFlo", None),
        Ok(b"Buffer overflow".to_vec()),
        "the global file without one"
    );
    assert_eq!(
        looked_up(&mut s, 0, "BufOFlo", None),
        Ok(b"Buffer overflow".to_vec())
    );
    let missing = looked_up(&mut s, DESCRIPTOR, "Nowhere", None).expect_err("no such token");
    assert_eq!(
        missing,
        (0xAC2, b"Message token Nowhere not found".to_vec())
    );
}

/// A path variable's elements are read as FileSwitch reads them, every space
/// dropped: a file in ResourceFS reached through spaced ones is found where
/// it lies.
#[test]
fn a_file_in_resources_through_a_spaced_path_is_found_in_place() {
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", FILE)]);
    s.kernel
        .os()
        .set_string_variable(b"Probe$Path", b"Resource s:$. Test .")
        .expect("set");
    s.write(NAME, b"Probe:Messages\0");
    let info = swi(
        &mut s,
        FILE_INFO,
        [0, NAME, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found");
    assert_eq!(info.r[0], 1, "usable in place");
}

#[test]
fn a_file_in_a_caller_s_buffer_is_copied_and_held_by_no_one() {
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", FILE)]);
    s.write(NAME, b"Resources:$.Test.Messages\0");
    let info = swi(
        &mut s,
        FILE_INFO,
        [0, NAME, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found");
    assert_eq!(info.r[0], 1, "usable in place");
    assert_eq!(info.r[2], crate::os::len32(FILE.len()) + 4);
    let buffer = DATA + 0x2000;
    swi(
        &mut s,
        OPEN_FILE,
        [DESCRIPTOR, NAME, buffer, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("opened");
    assert_eq!(s.peek(DESCRIPTOR + 8), buffer);
    assert_eq!(s.read(buffer + 4, FILE.len()), FILE);
    let original = BLOCK + 20 + 16 + 4;
    assert_eq!(s.read(original, 13), b"# A test file");
    s.write(original + 14, b"J");
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Hello", Some("x")),
        Ok(b"Hello, x!".to_vec()),
        "the copy is the file now"
    );
    swi(
        &mut s,
        CLOSE_FILE,
        [DESCRIPTOR, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("closed");
}

#[test]
fn a_name_resourcefs_does_not_hold_is_filing_s_error() {
    let mut s = session();
    let refused = open(&mut s, "Resources:$.No.Such").expect_err("absent");
    assert_eq!(
        refused,
        (0xD6, b"File 'Resources:$.No.Such' not found".to_vec())
    );
    let refused = open(&mut s, "Resources:$.Resources").expect_err("a directory");
    assert_eq!(refused.0, 0xA8);
}

#[test]
fn error_lookup_makes_its_block_in_the_ring_or_the_caller_s_buffer() {
    let mut s = with_file();
    s.poke(TOKEN, &[0x1234]);
    s.write(TOKEN + 4, b"Hello\0");
    s.write(TOKEN + 0x80, b"there\0");
    let (regs, _) = s.user_swi(
        X | ERROR_LOOKUP,
        [
            TOKEN,
            DESCRIPTOR,
            0,
            0,
            TOKEN + 0x80,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
    assert!(regs.flag(psr::V), "always an error");
    let first = regs.r[0];
    assert_eq!(s.peek(first), 0x1234);
    assert_eq!(s.error_text(first), b"Hello, there!");
    let mut seen = alloc::vec![first];
    for _ in 0..9 {
        let (regs, _) = s.user_swi(
            X | ERROR_LOOKUP,
            [
                TOKEN,
                DESCRIPTOR,
                0,
                0,
                TOKEN + 0x80,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
        );
        assert!(!seen.contains(&regs.r[0]), "the PRM's ten buffers in turn");
        seen.push(regs.r[0]);
    }
    let (regs, _) = s.user_swi(
        X | ERROR_LOOKUP,
        [TOKEN, DESCRIPTOR, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    assert_eq!(regs.r[0], first, "then the first again");
    let (regs, _) = s.user_swi(
        X | ERROR_LOOKUP,
        [
            TOKEN,
            DESCRIPTOR,
            BUFFER,
            12,
            TOKEN + 0x80,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
    assert_eq!(regs.r[0], BUFFER);
    assert_eq!(s.error_text(BUFFER), b"Hello, ", "cut to the buffer");
    let (copy, _) = s.user_swi(X | COPY_ERROR, [BUFFER, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert!(copy.flag(psr::V));
    assert_eq!(
        (s.peek(copy.r[0]), s.error_text(copy.r[0])),
        (0x1234, b"Hello, ".to_vec())
    );
}

#[test]
fn a_buffer_too_small_for_its_terminator_or_its_error_is_left_alone() {
    let mut s = with_file();
    s.write(TOKEN, b"Hello\0");
    s.write(BUFFER, &[0xA5; 16]);
    let regs = swi(
        &mut s,
        LOOKUP,
        [DESCRIPTOR, TOKEN, BUFFER, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found");
    assert_eq!(regs.r[3], 0);
    assert_eq!(s.read(BUFFER, 16), [0xA5; 16], "no room, nothing written");
    s.poke(TOKEN + 0x40, &[0x1234]);
    s.write(TOKEN + 0x44, b"Hello\0");
    for size in [1, 4] {
        let (regs, _) = s.user_swi(
            X | ERROR_LOOKUP,
            [
                TOKEN + 0x40,
                DESCRIPTOR,
                BUFFER,
                size,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
        );
        assert!(regs.flag(psr::V));
        assert_ne!(
            regs.r[0], BUFFER,
            "MessageTrans's own error, in its own buffer"
        );
        assert_eq!(s.error_text(regs.r[0]), b"Buffer overflow");
        assert_eq!(
            s.read(BUFFER, 16),
            [0xA5; 16],
            "{size} bytes: nothing written"
        );
    }
    let (regs, _) = s.user_swi(
        X | ERROR_LOOKUP,
        [
            TOKEN + 0x40,
            DESCRIPTOR,
            BUFFER,
            5,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
    assert_eq!(
        (regs.r[0], s.peek(BUFFER), s.read(BUFFER + 4, 2)),
        (BUFFER, 0x1234, alloc::vec![0, 0xA5]),
        "room for the number and a terminator"
    );
}

#[test]
fn gs_lookup_translates_what_it_finds() {
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", b"Bar:a|Mb<Gs$Test>\n")]);
    open(&mut s, "Resources:$.Test.Messages").expect("opened");
    s.write(TOKEN, b"Gs$Test\0");
    s.write(TOKEN + 0x20, b"c\0");
    swi(
        &mut s,
        0x24,
        [TOKEN, TOKEN + 0x20, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("set");
    s.write(TOKEN, b"Bar\0");
    let regs = swi(
        &mut s,
        GS_LOOKUP,
        [DESCRIPTOR, TOKEN, BUFFER, 64, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found");
    assert_eq!(s.read(BUFFER, regs.r[3] as usize), b"a\rbc");
}

#[test]
fn enumeration_gives_each_token_a_pattern_names_in_turn() {
    let mut s = with_file();
    s.write(TOKEN, b"Item*\0");
    let mut at = 0;
    let mut seen = Vec::new();
    loop {
        let regs = swi(
            &mut s,
            ENUMERATE_TOKENS,
            [DESCRIPTOR, TOKEN, BUFFER, 32, at, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .expect("walked");
        if regs.r[2] == 0 {
            break;
        }
        seen.push(s.read(BUFFER, regs.r[3] as usize));
        assert_eq!(
            s.read(BUFFER + regs.r[3], 1),
            [0],
            "the pattern's terminator"
        );
        at = regs.r[4];
    }
    assert_eq!(seen, [b"Item1".to_vec(), b"Item2".to_vec()]);
    s.write(TOKEN, b"I*m\0");
    let misplaced = swi(
        &mut s,
        ENUMERATE_TOKENS,
        [DESCRIPTOR, TOKEN, BUFFER, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    assert_eq!(misplaced.expect_err("a misplaced star").0, 0xAC0);
    s.write(TOKEN, b"Item1\0");
    let small = swi(
        &mut s,
        ENUMERATE_TOKENS,
        [DESCRIPTOR, TOKEN, BUFFER, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    assert_eq!(
        small.expect_err("no room"),
        (0x2C1, b"Buffer overflow".to_vec())
    );
}

#[test]
fn menus_are_built_from_their_tokens() {
    let mut s = with_file();
    let definition = DATA + 0x3000;
    let mut bytes = b"Menu\0".to_vec();
    bytes.extend_from_slice(&[7, 2, 7, 0, 44, 0]);
    let item = |bytes: &mut Vec<u8>, token: &[u8], flags: u32| {
        bytes.extend_from_slice(token);
        bytes.push(0);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        for word in [flags, 0, 0x0700_0021] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    };
    // The definition is word-aligned where it sits, as the macros lay it.
    item(&mut bytes, b"Item1", 0);
    item(&mut bytes, b"Item2", 1 << 7);
    bytes.push(0);
    s.write(definition, &bytes);
    let out = DATA + 0x3800;
    let regs = swi(
        &mut s,
        MAKE_MENUS,
        [DESCRIPTOR, definition, out, 256, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("built");
    assert_eq!(s.read(out, 5), b"Menu\0");
    assert_eq!(s.read(out + 12, 4), [7, 2, 7, 0]);
    assert_eq!((s.peek(out + 20), s.peek(out + 24)), (44, 0));
    assert_eq!(s.peek(out + 28), 0, "the first item's flags");
    assert_eq!(s.read(out + 28 + 12, 6), b"First\0");
    assert_eq!(
        s.read(out + 52 + 12, 12),
        b"A longer se\0",
        "eleven characters and a zero"
    );
    assert_eq!(s.peek(out + 16), 11 * 16 + 12, "the widest item");
    assert_eq!(regs.r[2], out + 28 + 48);
    assert_eq!(
        regs.r[3],
        256 - 28,
        "a menu's header taken from the size, as RISC OS takes it"
    );
    let short = DATA + 0x3C00;
    s.write(short, &[0xA5; 96]);
    let room = 28 + 24 + 4;
    let refused = swi(
        &mut s,
        MAKE_MENUS,
        [
            DESCRIPTOR, definition, short, room, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ],
    );
    assert_eq!(refused.expect_err("no room for the second item").0, 0x2C1);
    assert_eq!(
        s.read(short + room, 40),
        [0xA5; 40],
        "nothing past the buffer, where RISC OS's runs over"
    );
}

#[test]
fn closing_frees_what_is_held_and_a_missing_block_is_refused() {
    let mut s = with_file();
    let held = s.peek(DESCRIPTOR + 8);
    assert!(s.kernel.os().world.message_trans.open.contains(&held));
    swi(
        &mut s,
        CLOSE_FILE,
        [DESCRIPTOR, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("closed");
    assert!(!s.kernel.os().world.message_trans.open.contains(&held));
    assert_eq!(s.read(DESCRIPTOR, 12), [0; 12]);
    let refused = swi(&mut s, CLOSE_FILE, [0; 13]).expect_err("no block");
    assert_eq!(
        refused,
        (0xAC1, b"Not a valid message file descriptor".to_vec())
    );
}

#[test]
fn a_file_held_in_place_follows_a_newer_registration() {
    let mut s = with_file();
    register(
        &mut s,
        BLOCK + 0x800,
        &[("Test.Messages", b"Plain:Replaced\n")],
    );
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Plain", None),
        Ok(b"Replaced".to_vec())
    );
    swi(
        &mut s,
        DEREGISTER_FILES,
        [BLOCK + 0x800, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("deregistered");
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Plain", None),
        Ok(b"Just text".to_vec())
    );
}

#[test]
fn the_kernel_s_errors_come_through_messagetrans_once_its_file_is_open() {
    let mut s = session();
    assert!(s.kernel.os().world.kernel_messages.is_open());
    let workspace = s
        .kernel
        .os()
        .world
        .message_trans
        .workspace
        .expect("running");
    let refused = s.user_swi(X | 0x7_FFFF, [0; 13]).0;
    assert!(refused.flag(psr::V));
    assert!(
        (workspace..workspace + super::WORKSPACE).contains(&refused.r[0]),
        "in MessageTrans's ring"
    );
    register(
        &mut s,
        BLOCK,
        &[(
            "Resources.Kernel.Messages",
            b"UnknownSwiNumber:Unheard-of SWI &%0\n",
        )],
    );
    let refused = s.user_swi(X | 0x7_FFFF, [0; 13]).0;
    assert_eq!(
        s.error_text(refused.r[0]),
        b"Unheard-of SWI &5FFFF",
        "the newer file's text"
    );
}

#[test]
fn a_dead_messagetrans_leaves_its_callers_to_open_again_and_the_kernel_its_own_texts() {
    let mut s = with_file();
    crate::cli::tests::cli(&mut s, "RMKill MessageTrans").expect("killed");
    assert_eq!(s.peek(DESCRIPTOR + 4) & flag::REOPEN, flag::REOPEN);
    let refused = s.user_swi(X | 0x7_FFFF, [0; 13]).0;
    assert_eq!(
        s.error_text(refused.r[0]),
        b"SWI &5FFFF not known",
        "the kernel's own text"
    );
    crate::cli::tests::cli(&mut s, "RMReInit MessageTrans").expect("started again");
    assert_eq!(
        looked_up(&mut s, DESCRIPTOR, "Plain", None),
        Ok(b"Just text".to_vec()),
        "opened again at its use"
    );
}

/// The tokens RISC OS 5.30's global file holds, each with the parameters its
/// text takes, in order, as recorded with `P0` to `P3` for them.
const GLOBAL_TOKENS: [(&str, &[u8]); 58] = [
    ("Escape", &[]),
    ("Fatal", &[0]),
    ("IsAFil", &[0]),
    ("IsntFil", &[0]),
    ("IsADir", &[0]),
    ("IsntDir", &[0]),
    ("NoFile", &[0]),
    ("NoDir", &[0]),
    ("NoAny", &[0]),
    ("TypsBad", &[]),
    ("BadRen", &[]),
    ("BadAcc", &[]),
    ("OpnFils", &[]),
    ("BadName", &[0, 1]),
    ("LongNam", &[0, 1]),
    ("Channel", &[]),
    ("BadSWI", &[0]),
    ("ModInUs", &[0]),
    ("StrOFlo", &[]),
    ("NumOFlo", &[]),
    ("BufOFlo", &[]),
    ("BadStn", &[]),
    ("BadNet", &[]),
    ("FullNet", &[]),
    ("NoEco", &[]),
    ("BadRead", &[]),
    ("BadWrt", &[]),
    ("DataLst", &[]),
    ("BadFSOp", &[0]),
    ("FSNoRd", &[0]),
    ("FSNoWrt", &[0]),
    ("FSInUse", &[0]),
    ("BadAddress", &[]),
    ("NoStore", &[]),
    ("RAMLoadC", &[0]),
    ("DDS0", &[0, 1]),
    ("DDS1", &[0, 1]),
    ("DDS2", &[0, 1]),
    ("DDS3", &[0, 1]),
    ("CSDS", &[0]),
    ("CSDSU", &[0]),
    ("LDS", &[0]),
    ("LDSU", &[0]),
    ("URDS", &[0]),
    ("URDSU", &[0]),
    ("Dr", &[]),
    ("App", &[]),
    ("ExDt", &[2]),
    ("ExLdEx", &[0, 1]),
    ("UseDesk", &[0]),
    ("AppQuit", &[0, 0]),
    ("NoMem", &[]),
    ("BadHard", &[]),
    ("HWDep", &[]),
    ("BadParm", &[]),
    ("NoWimp", &[]),
    ("NeedMod", &[0, 1]),
    ("NumParm", &[]),
];

/// An application's error looked up in the global file is found, its
/// parameters where RISC OS 5.30 puts them.
#[test]
fn the_global_file_holds_each_token_risc_os_5_30_s_does_taking_its_parameters() {
    let mut s = session();
    let parameters = [0, 1, 2, 3].map(|n| TOKEN + 0x40 + 8 * n);
    for (n, at) in (0..).zip(parameters) {
        s.write(at, &[b'P', b'0' + n, 0]);
    }
    for (token, recorded) in GLOBAL_TOKENS {
        let mut name = token.as_bytes().to_vec();
        name.push(0);
        s.write(TOKEN, &name);
        let [p0, p1, p2, p3] = parameters;
        let regs = swi(
            &mut s,
            LOOKUP,
            [0, TOKEN, BUFFER, 0x100, p0, p1, p2, p3, 0, 0, 0, 0, 0],
        )
        .unwrap_or_else(|refused| panic!("{token}: {refused:?}"));
        let text = s.read(regs.r[2], regs.r[3] as usize);
        let taken: Vec<u8> = text
            .windows(2)
            .filter(|pair| pair[0] == b'P' && (b'0'..=b'3').contains(&pair[1]))
            .map(|pair| pair[1] - b'0')
            .collect();
        assert_eq!(taken, recorded, "{token}");
    }
    assert_eq!(
        looked_up(&mut s, 0, "ExDt", None),
        Ok(b"%24:%mi:%se %dy-%m3-%ce%yr".to_vec()),
        "a time format, its codes kept where no parameter is given"
    );
}

#[test]
fn the_dictionary_is_the_kernel_s_and_a_bad_swi_names_messagetrans() {
    let mut s = session();
    let regs = swi(&mut s, DICTIONARY, [0; 13]).expect("found");
    assert_eq!(s.read(regs.r[0], 1), [0], "no words");
    let refused = swi(&mut s, super::CHUNK + 10, [0; 13]).expect_err("no such SWI");
    assert_eq!(
        refused,
        (0x110, b"Module MessageTrans provides no such SWI".to_vec())
    );
}

/// A session holding `file` as the test's messages, opened through the
/// test's descriptor.
fn with_messages(file: &[u8]) -> Session {
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", file)]);
    open(&mut s, "Resources:$.Test.Messages").expect("opened");
    s
}

#[test]
fn a_lookup_holds_no_more_of_its_expansion_than_it_writes_whatever_room_it_names() {
    let mut s = with_file();
    s.write(TOKEN, b"Hello\0");
    s.write(TOKEN + 0x80, b"world\0");
    let mut registers = [0; 13];
    registers[..5].copy_from_slice(&[DESCRIPTOR, TOKEN, BUFFER, u32::MAX, TOKEN + 0x80]);
    let regs = swi(&mut s, LOOKUP, registers).expect("expanded");
    assert_eq!(regs.r[3], 13);
    assert_eq!(s.read(BUFFER, 14), b"Hello, world!\0");

    let value: Vec<u8> = (0..1500u32).map(|n| b'a' + (n % 26) as u8).collect();
    let mut file = b"Long:".to_vec();
    file.extend_from_slice(&value);
    file.extend_from_slice(b"\nPad:to be indexed, past the least an index takes\n");
    let mut s = with_messages(&file);
    s.write(TOKEN, b"Long\0");
    let far = DATA + 0x8000;
    for (room, held) in [(1000, 999), (u32::MAX, 1500)] {
        let regs = swi(
            &mut s,
            LOOKUP,
            [DESCRIPTOR, TOKEN, far, room, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .expect("expanded");
        assert_eq!(regs.r[3], held, "room {room:#x}");
        assert_eq!(s.read(far, held as usize), &value[..held as usize]);
        assert_eq!(s.read(far + held, 1), [0], "terminated");
    }
}

#[test]
fn an_expansion_into_a_buffer_running_off_memory_stops_at_the_abort() {
    let mut s = session();
    let end = crate::memory::layout::APPLICATION + crate::testkit::SLOT_BYTES;
    let mut os = s.kernel.os();
    let mut sink = super::IntoBuffer {
        os: &mut os,
        buffer: end - 100,
        room: u32::MAX,
        written: 0,
        piece: [0; super::PIECE],
        held: 0,
        fault: None,
    };
    assert!(!super::scan::Sink::take(&mut sink, &[b'x'; 2000]));
    assert!(matches!(sink.fault, Some(crate::os::Fail::Unwind(_))));
    assert_eq!(sink.written, 0, "nothing counted past the abort");
}

#[test]
fn an_indexed_value_is_measured_across_pieces_an_escape_carried_between_them() {
    let mut value = alloc::vec![b'v'; 1100];
    value[511] = crate::dictionary::ESCAPE;
    value[512] = b'\n';
    let mut file = b"Long:".to_vec();
    file.extend_from_slice(&value);
    file.extend_from_slice(b"\nPad:to be indexed, past the least an index takes\nOpen:never ended");
    let mut s = with_messages(&file);
    s.write(TOKEN, b"Long\0");
    let regs = swi(
        &mut s,
        LOOKUP,
        [DESCRIPTOR, TOKEN, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    )
    .expect("found in place");
    assert_eq!(regs.r[3], 1100, "the escaped line feed does not end it");
    s.write(TOKEN, b"Open\0");
    assert!(
        swi(
            &mut s,
            LOOKUP,
            [DESCRIPTOR, TOKEN, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .is_err(),
        "a value the file ends inside is not there"
    );
}

#[test]
fn enumeration_read_a_piece_at_a_time_gives_what_the_whole_file_does() {
    let mut file = Vec::new();
    for n in 0..400usize {
        let line = match n % 7 {
            0 => alloc::format!("# comment {n}: {}\n", "pad ".repeat(n % 9)),
            1 => alloc::format!("Alias{n}/Other{n}:aliased\n"),
            2 => alloc::format!("Alone{n}\nShared{n}:shared value\n"),
            _ => alloc::format!("Tok{n}:value {n} {}\n", "x".repeat(n % 50)),
        };
        file.extend_from_slice(line.as_bytes());
    }
    let mut s = with_messages(&file);
    for pattern in [
        &b"*"[..],
        b"Tok*",
        b"Tok1?",
        b"T?k2*",
        b"Alias*",
        b"Other39*",
        b"Shared*",
        b"Nothing*",
        b"Tok399",
    ] {
        let mut expected = Vec::new();
        let mut at = 0;
        while let Some((token, next)) = super::scan::next_token(&file, pattern, at) {
            expected.push(file[token].to_vec());
            at = next;
        }
        let mut text = pattern.to_vec();
        text.push(0);
        s.write(TOKEN, &text);
        let mut seen = Vec::new();
        let mut at = 0;
        loop {
            let regs = swi(
                &mut s,
                ENUMERATE_TOKENS,
                [DESCRIPTOR, TOKEN, BUFFER, 32, at, 0, 0, 0, 0, 0, 0, 0, 0],
            )
            .expect("walked");
            if regs.r[2] == 0 {
                break;
            }
            seen.push(s.read(BUFFER, regs.r[3] as usize));
            at = regs.r[4];
        }
        assert_eq!(
            seen,
            expected,
            "{}",
            alloc::string::String::from_utf8_lossy(pattern)
        );
    }
}

#[test]
fn a_lookup_no_index_serves_read_a_piece_at_a_time_finds_what_the_whole_file_does() {
    let mut file = Vec::new();
    for n in 0..400usize {
        let line = match n % 5 {
            0 => alloc::format!("# comment {n}: {}\n", "pad ".repeat(n % 9)),
            1 => alloc::format!("Alias{n}/Other{n}:aliased {n}\n"),
            2 => alloc::format!("Wild{}?:wild {n}\n", n / 10),
            _ => alloc::format!("Tok{n}:value {n} {}\n", "x".repeat(n % 50)),
        };
        file.extend_from_slice(line.as_bytes());
    }
    let mut s = session();
    register(&mut s, BLOCK, &[("Test.Messages", &file)]);
    s.write(NAME, b"Resources:$.Test.Messages\0");
    let mut slow = [0; 13];
    slow[..4].copy_from_slice(&[DESCRIPTOR, NAME, 0, u32::from_le_bytes(*b"SLOW")]);
    swi(&mut s, OPEN_FILE, slow).expect("opened unindexed");
    for token in [
        &b"Tok3"[..],
        b"Tok123",
        b"Other391",
        b"Tok399",
        b"Wild397",
        b"Nothing",
    ] {
        let expected = super::scan::find(&file, token).and_then(|at| {
            let length = super::scan::value_length(&file, at)?;
            Some(file[at..at + length].to_vec())
        });
        assert_eq!(expected.is_some(), token != b"Nothing", "the file as built");
        let mut text = token.to_vec();
        text.push(0);
        s.write(TOKEN, &text);
        let found = swi(
            &mut s,
            LOOKUP,
            [DESCRIPTOR, TOKEN, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        )
        .ok()
        .map(|regs| s.read(regs.r[2], regs.r[3] as usize));
        assert_eq!(
            found,
            expected,
            "{}",
            alloc::string::String::from_utf8_lossy(token)
        );
    }
}
