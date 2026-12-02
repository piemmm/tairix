use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::cli::tests::{cli, session, written};
use crate::input::InputEvent;
use crate::memory::layout::{APPLICATION, HIGH_ZERO_PAGE, RISC_OS_5};
use crate::memory::Bits;
use crate::os::Outcome;
use crate::swi::os::CLI;
use crate::swi::X;
use crate::testkit::asm;
use crate::testkit::{Session, CODE, DATA, SLOT_BYTES};
use tairix_riscos_arm::mmu::PAGE_SIZE;

/// Where the memory displays read from: the ramp `5n + 32`, at an address
/// whose low digit is Debugger 2.08's probe's.
const RAMP: u32 = DATA + 0x40C;

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn ramped() -> Session {
    let mut s = session();
    let bytes: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(5).wrapping_add(32))
        .collect();
    s.write(RAMP, &bytes);
    s
}

fn number(s: &mut Session, line: &str) -> u32 {
    cli(s, line).expect_err("refused").0
}

#[test]
fn memory_shows_a_range_in_each_unit() {
    let mut s = ramped();
    let shown = text(&written(&mut s, &format!("Memory {RAMP:X} +20")));
    let at = RAMP;
    assert_eq!(
        shown,
        format!(
            "\n\rLocation :     F E D C     3 2 1 0     7 6 5 4     B A 9 8 :    Characters\n\r\
             {at:08X} :    2F2A2520    433E3934    57524D48    6B66615C :  %*/49>CHMRW\\afk\n\r\
             {:08X} :    7F7A7570    938E8984    A7A29D98    BBB6B1AC : puz.{}\n\r",
            at + 16,
            text(&[0x84, 0x89, 0x8E, 0x93, 0x98, 0x9D, 0xA2, 0xA7, 0xAC, 0xB1, 0xB6, 0xBB]),
        )
    );
    let bytes = text(&written(&mut s, &format!("Memory B {RAMP:X} + 4 + 2")));
    assert!(
        bytes.ends_with(&format!(
            "{:08X} : 34 39{} : 49\n\r",
            RAMP + 4,
            " ".repeat(42)
        )),
        "{bytes}"
    );
    let halves = written(&mut s, &format!("Memory H {:X} {:X}", RAMP, RAMP + 4));
    assert!(text(&halves).contains(&format!("{RAMP:08X} :  2520  2F2A{}", " ".repeat(36))));
    let doubles = text(&written(&mut s, &format!("Memory D {:X} - 8", RAMP + 0x14)));
    let row = format!(
        "{:08X} :        7F7A75706B66615C{} : \\afkpuz.\n\r",
        RAMP + 0xC,
        " ".repeat(24)
    );
    assert!(doubles.ends_with(&row), "{doubles}");
    assert!(
        doubles.contains(":         F E D C B A 9 8         7 6 5 4 3 2 1 0 :"),
        "{doubles}"
    );
    let widened = text(&written(&mut s, &format!("Memory D {RAMP:X} +8")));
    assert!(
        widened.contains(&format!("\n\r{:08X} :", RAMP - 4)),
        "whole doublewords: {widened}"
    );
    let lone = text(&written(&mut s, "Memory B"));
    assert!(
        lone.contains("\n\r00000008 :"),
        "an option with no address after it is the address, in whole words: {lone}"
    );
    assert_eq!(
        text(&written(&mut s, &format!("Memory {RAMP:X}")))
            .matches("\n\r")
            .count(),
        18,
        "256 bytes"
    );
}

#[test]
fn a_display_at_the_top_of_memory_heads_its_columns_by_the_low_digit() {
    for (line, heading) in [
        (
            "Memory FFFFFFF4",
            ":     7 6 5 4     B A 9 8     F E D C     3 2 1 0 :",
        ),
        (
            "Memory B FFFFFFFF",
            ":  F  0  1  2  3  4  5  6  7  8  9  A  B  C  D  E :",
        ),
        (
            "Memory 4 - 10",
            ":     7 6 5 4     B A 9 8     F E D C     3 2 1 0 :",
        ),
    ] {
        let mut s = session();
        let mut typed = line.as_bytes().to_vec();
        typed.push(b'\r');
        s.write(DATA, &typed);
        // The heading is written before the first row is read, which aborts
        // where nothing is mapped.
        s.start_swi(X | CLI, [DATA, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let shown = text(&s.output());
        assert!(shown.contains(heading), "{line}: {shown}");
    }
}

#[test]
fn memory_refuses_what_it_cannot_read_as_a_range() {
    let mut s = session();
    for line in [
        "Memory zz",
        "Memory 8000 +",
        "Memory Q 8000",
        "Memory 9000 8000",
        "MemoryI x",
        "Where x",
        "Where 8000 9000",
        "ShowRegs x",
        "ShowFPRegs x",
    ] {
        assert_eq!(number(&mut s, line), 0xDC, "{line}");
    }
}

#[test]
fn memory_alter_changes_a_unit_and_says_what_it_was() {
    let mut s = ramped();
    let said = text(&written(&mut s, &format!("MemoryA {RAMP:X} 12345678")));
    assert_eq!(
        said,
        format!("The word at &{RAMP:08X} is now &12345678, from &2F2A2520\n\r")
    );
    assert_eq!(s.peek(RAMP), 0x1234_5678);
    let said = text(&written(&mut s, &format!("MemoryA B {:X} 19A", RAMP + 4)));
    assert_eq!(
        said,
        format!("The byte at &{:08X} is now &9A, from &34\n\r", RAMP + 4),
        "the low byte"
    );
    let said = text(&written(&mut s, &format!("MemoryA H {:X} BEEF", RAMP + 5)));
    assert!(said.starts_with("The halfword at"), "{said}");
    assert_eq!(
        s.read(RAMP + 4, 3),
        [0x9A, 0xEF, 0xBE],
        "a halfword needs no alignment"
    );
    let said = text(&written(
        &mut s,
        &format!("MemoryA D {:X} 1122334455667788", RAMP + 8),
    ));
    assert_eq!(
        said,
        format!(
            "The doubleword at &{:08X} is now &1122334455667788, from &6B66615C57524D48\n\r",
            RAMP + 8
        )
    );
    assert_eq!(number(&mut s, "MemoryA x 1"), 0xDC);
    assert_eq!(number(&mut s, "MemoryA 8000 zz"), 0xDC);
}

#[test]
fn memory_alter_without_a_value_edits_unit_by_unit() {
    let mut s = ramped();
    for (n, &key) in b"AB\r-\r\r.\r".iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), InputEvent::Key(key));
    }
    s.stop_without_input.set(true);
    let shown = text(&written(&mut s, &format!("MemoryA B {RAMP:X}")));
    assert_eq!(
        s.read(RAMP, 2),
        [0xAB, 0x25],
        "the first changed, the second kept"
    );
    assert!(
        shown.contains(&format!("&{RAMP:08X} holds &20, now")),
        "{shown}"
    );
    assert_eq!(
        shown
            .matches(&format!("&{:08X} holds &25, now", RAMP + 1))
            .count(),
        2,
        "{shown}"
    );
    assert_eq!(
        shown.matches("holds &AB").count(),
        1,
        "back to the first: {shown}"
    );
}

#[test]
fn memory_i_lists_instructions_and_marks_breakpoints() {
    let mut s = session();
    s.write(RAMP_THUMB, &[0x43, 0x20]);
    s.poke(CODE, &[asm::mov(0, 1), asm::mov(1, 2), asm::mov_pc_lr()]);
    cli(&mut s, &format!("BreakSet {:X}", CODE + 4)).expect("set");
    let raw = written(&mut s, &format!("MemoryI {CODE:X} +C"));
    let mut first = format!("{CODE:08X} : ").into_bytes();
    first.extend_from_slice(&[b'.', b'.', 0xA0, 0xE3]);
    first.extend_from_slice(b" : E3A00001 : MOV     R0,#1\n\r");
    assert!(raw.starts_with(&first), "{}", text(&raw));
    let listed = text(&raw);
    let lines: Vec<&str> = listed.split("\n\r").collect();
    assert!(
        lines[1].starts_with(&format!("{:08X} : ", CODE + 4))
            && lines[1].contains("E3A01002 * MOV     R1,#2"),
        "{listed}"
    );
    assert!(
        lines[2].ends_with(": E1A0F00E : MOV     PC,R14"),
        "{listed}"
    );
    let thumb = text(&written(&mut s, &format!("MemoryI T {RAMP_THUMB:X} +2")));
    assert!(thumb.contains(" : 2043 : MOV     R0,#&43"), "{thumb}");
    assert_eq!(
        text(&written(&mut s, &format!("MemoryI {CODE:X}")))
            .matches("\n\r")
            .count(),
        24
    );
}

const RAMP_THUMB: u32 = DATA + 0x600;

#[test]
fn breakpoints_are_set_listed_and_cleared_as_debugger_2_08_s_are() {
    let mut s = session();
    assert_eq!(
        text(&written(&mut s, "BreakList")),
        "No breakpoints are set.\n\r"
    );
    s.poke(CODE, &[asm::mov(0, 1)]);
    cli(&mut s, &format!("BreakSet {CODE:X}")).expect("set");
    cli(&mut s, &format!("BreakSet {CODE:X}")).expect("set again is no error");
    cli(&mut s, &format!("BreakSet {:X}", CODE + 9)).expect("a halfword's");
    let listed = text(&written(&mut s, "BreakList"));
    assert_eq!(
        listed,
        format!(
            "Address     Word\n\r{CODE:08X}    E3A00001\n\r{:08X}    00000000\n\r",
            CODE + 8
        )
    );
    assert_eq!(number(&mut s, "BreakSet x"), 0x16B, "a bad number");
    assert_eq!(number(&mut s, "BreakClr x"), 0xDC, "a syntax error");
    assert_eq!(
        number(&mut s, &format!("BreakClr {:X}", CODE + 4)),
        0x800,
        "none there"
    );
    cli(&mut s, &format!("BreakClr {:X}", CODE + 8)).expect("cleared");
    for n in 1..16 {
        cli(&mut s, &format!("BreakSet {:X}", DATA + 4 * n)).expect("room");
    }
    assert_eq!(
        number(&mut s, &format!("BreakSet {:X}", DATA + 0x100)),
        0x803,
        "sixteen at most"
    );
    for (n, &key) in b"y".iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), InputEvent::Key(key));
    }
    let asked = text(&written(&mut s, "BreakClr"));
    assert!(
        asked.starts_with("Clear every breakpoint? [Y/N]"),
        "{asked}"
    );
    assert_eq!(
        text(&written(&mut s, "BreakList")),
        "No breakpoints are set.\n\r"
    );
    assert!(
        s.kernel.os().world.processor.cpu().debug().is_none(),
        "the unit is off with none set"
    );
}

#[test]
fn a_breakpoint_in_another_task_s_memory_is_cleared_from_this_one() {
    let mut s = session();
    cli(&mut s, &format!("BreakSet {CODE:X}")).expect("set");
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    s.capture_here();
    assert!(!s.kernel.os().guest_breaks_at(CODE), "not this task's");
    cli(&mut s, &format!("BreakClr {CODE:X}")).expect("cleared");
    assert_eq!(
        text(&written(&mut s, "BreakList")),
        "No breakpoints are set.\n\r"
    );
}

#[test]
fn a_physical_address_names_its_page_whichever_task_holds_it() {
    // Clear of the command lines `cli` writes at `DATA`.
    let at = DATA + 0x200;
    let mut s = session();
    s.write(at, &[0x11, 0x22, 0x33, 0x44]);
    let page = s.kernel.os().memory.page_at(at).expect("mapped");
    let physical = page * PAGE_SIZE + at % PAGE_SIZE;
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    s.capture_here();
    s.write(at, &[0x55; 4]);
    let shown = text(&written(&mut s, &format!("Memory P B {physical:X} +4")));
    assert!(
        shown.contains(" : 11 22 33 44 "),
        "the other task's: {shown}"
    );
    cli(&mut s, &format!("MemoryA P B {physical:X} 99")).expect("altered");
    assert_eq!(s.read(at, 4), [0x55; 4], "this task's own untouched");
    let altered = text(&written(&mut s, &format!("Memory P B {physical:X} +4")));
    assert!(altered.contains(" : 99 22 33 44 "), "{altered}");
}

/// Whether the processor's debug unit holds a breakpoint at `address`.
fn held(s: &mut Session, address: u32) -> bool {
    let cpu = s.kernel.os().world.processor.cpu();
    cpu.debug().is_some_and(|unit| unit.breaks_at(address))
}

#[test]
fn a_breakpoint_change_the_host_has_no_room_for_changes_nothing() {
    use tairix_fuzzseed::meter::{metered, refusing_after};
    let mut s = session();
    let (first, second) = (CODE, CODE + 8);
    s.kernel
        .os()
        .set_guest_breakpoint(first)
        .expect("set")
        .expect("room");
    let (_, setting) = metered(|| s.kernel.os().set_guest_breakpoint(second));
    s.kernel
        .os()
        .clear_guest_breakpoint(second)
        .expect("cleared")
        .expect("held");
    assert!(setting.allocations > 0, "nothing to refuse");
    for granted in 0..setting.allocations {
        let set = refusing_after(granted, || s.kernel.os().set_guest_breakpoint(second));
        match set {
            Ok(Ok(())) => {
                s.kernel
                    .os()
                    .clear_guest_breakpoint(second)
                    .expect("cleared")
                    .expect("held");
            }
            Ok(Err(refused)) => panic!("{refused:?} at request {granted}"),
            Err(_) => {
                let listed: Vec<u32> = s
                    .kernel
                    .os()
                    .world
                    .probe
                    .guest()
                    .iter()
                    .map(|set| set.address)
                    .collect();
                assert_eq!(listed, [first], "listed at request {granted}");
                assert!(
                    held(&mut s, first) && !held(&mut s, second),
                    "held at request {granted}"
                );
            }
        }
    }
    let cleared = refusing_after(0, || s.kernel.os().clear_guest_breakpoint(first));
    assert!(cleared.is_err(), "clearing needs room too");
    assert_eq!(s.kernel.os().world.probe.guest().len(), 1, "still listed");
    assert!(held(&mut s, first), "and still held");
    let all = refusing_after(0, || s.kernel.os().clear_guest_breakpoints());
    assert!(all.is_err());
    assert_eq!(s.kernel.os().world.probe.guest().len(), 1);
    assert!(held(&mut s, first));
}

#[test]
fn a_breakpoint_lists_the_word_of_the_task_that_set_it() {
    let mut s = session();
    s.poke(CODE, &[asm::mov(0, 1)]);
    cli(&mut s, &format!("BreakSet {CODE:X}")).expect("set");
    s.kernel.os().launch_context().expect("launched");
    s.application(Bits::Bit32, SLOT_BYTES);
    s.capture_here();
    s.poke(CODE, &[asm::mov(1, 2)]);
    assert_eq!(
        text(&written(&mut s, "BreakList")),
        format!("Address     Word\n\r{CODE:08X}    E3A00001\n\r")
    );
}

/// A program at `CODE` that adds 1 and 2 into R0 and then loops, with a
/// breakpoint at the add's second operand's move.
fn stopping(s: &mut Session, typed: &[u8]) -> (Outcome, String) {
    s.poke(
        CODE,
        &[
            asm::mov(0, 1),
            asm::mov(1, 2),
            asm::add_reg(0, 0, 1),
            asm::b(CODE + 12, CODE + 12),
        ],
    );
    cli(s, &format!("BreakSet {:X}", CODE + 4)).expect("set");
    for (n, &key) in typed.iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), InputEvent::Key(key));
    }
    s.stop_without_input.set(true);
    s.enter(Bits::Bit32, CODE, [0; 13]);
    let outcome = s.run(10_000);
    (outcome, text(&s.output()))
}

#[test]
fn a_breakpoint_reached_stops_the_program_at_the_prompt_until_continue() {
    let mut s = session();
    let (outcome, shown) = stopping(&mut s, b"Memory B 0 +1\rContinue\r");
    assert_eq!(outcome, Outcome::Budget, "the program ran on into its loop");
    let at = CODE + 4;
    assert!(
        shown.starts_with(&format!(
            "Stopped at the breakpoint at &{at:08X}\n\rRegisters saved at &"
        )),
        "{shown}"
    );
    assert!(shown.contains("R0  = 00000001 R1  = 00000000"), "{shown}");
    assert!(shown.contains(&format!("R15 = {at:08X}")), "{shown}");
    assert!(
        shown.contains("Mode USR32, flags nzcvqjggggeaift, PSR 00000010"),
        "{shown}"
    );
    assert!(shown.contains("\n\rDebug*"), "{shown}");
    assert!(
        shown.contains(&format!("Going on from the breakpoint at &{at:08X}")),
        "{shown}"
    );
    assert_eq!(
        s.regs().r[0],
        3,
        "the stopped instruction ran on continuing"
    );
    let again = text(&written(&mut s, "ShowRegs"));
    assert!(
        again.contains(&format!("R15 = {at:08X}")),
        "the dump stays: {again}"
    );
}

#[test]
fn continue_at_a_prompt_given_from_a_stop_s_goes_on_from_the_stop() {
    let mut s = session();
    let (outcome, shown) = stopping(&mut s, b"Debug\rContinue\r");
    assert_eq!(outcome, Outcome::Budget, "the program ran on: {shown}");
    assert_eq!(s.regs().r[0], 3, "from the breakpoint: {shown}");
}

#[test]
fn escape_at_a_breakpoint_s_prompt_is_the_program_s_error() {
    let mut s = session();
    let (outcome, shown) = stopping(&mut s, b"\x1B");
    assert!(shown.contains("\n\rDebug*"), "{shown}");
    assert_ne!(s.regs().r[0], 3, "the program did not go on: {outcome:?}");
}

#[test]
fn debug_gives_the_prompt_until_escape() {
    let mut s = session();
    for (n, &key) in b"Continue\rBreakList\r\x1B".iter().enumerate() {
        s.arrive(10 * (n as u64 + 1), InputEvent::Key(key));
    }
    s.stop_without_input.set(true);
    let refused = cli(&mut s, "Debug");
    assert_eq!(
        refused.map_err(|(number, _)| number),
        Err(0x11),
        "Escape is its error"
    );
    let shown = text(&s.output());
    assert!(
        shown.contains("No breakpoint has stopped the program."),
        "{shown}"
    );
    assert!(shown.contains("No breakpoints are set."), "{shown}");
}

#[test]
fn where_names_what_an_address_lies_in() {
    let mut s = session();
    let said = |s: &mut Session, address: u32| text(&written(s, &format!("Where {address:X}")));
    assert_eq!(
        said(&mut s, APPLICATION + 0x12AC),
        format!(
            "&{:08X} is &000012AC into application memory\n\r",
            APPLICATION + 0x12AC
        )
    );
    let module = s
        .kernel
        .os()
        .module_of(&super::super::DEBUGGER)
        .expect("active");
    assert!(said(&mut s, module + 0x10).ends_with("into module 'Debugger'\n\r"));
    let host = RISC_OS_5.host.start;
    assert_eq!(
        said(&mut s, host + 8),
        format!("&{:08X} is &00000008 into the kernel\n\r", host + 8)
    );
    assert!(said(&mut s, RISC_OS_5.rma.start + 0x40).contains("into dynamic area '"));
    assert!(said(&mut s, HIGH_ZERO_PAGE + 0x100).ends_with("is system workspace\n\r"));
    assert_eq!(said(&mut s, 0xFE00_0000), "&FE000000 is in no memory\n\r");
}

#[test]
fn show_fp_regs_shows_fpemulator_s_dump() {
    let mut s = session();
    let shown = text(&written(&mut s, "ShowFPRegs"));
    assert!(
        shown.starts_with("Floating point registers saved at &"),
        "{shown}"
    );
    assert!(shown.contains("F0 = 0 0000 0 0000000000000000"), "{shown}");
    assert!(shown.contains("FPSR = 01070000"), "{shown}");
    assert!(shown.contains("F7 = 0.000000000000000000"), "{shown}");
    assert!(shown.contains("System:  FPE 400"), "{shown}");
    assert!(
        shown.contains("Traps enabled:    ix uf OF DZ IO"),
        "{shown}"
    );
}

#[test]
fn init_store_fills_application_memory() {
    let mut s = session();
    // The command overwrites the test's own code in application memory, so
    // it is called directly rather than from that code.
    let tail = RISC_OS_5.rma.start + 0x100;
    let mut os = s.kernel.os();
    let mut regs = crate::os::Regs::default();
    for (line, word) in [("12345678\r", 0x1234_5678), ("\r", 0xE7FF_FFFF)] {
        os.write_bytes(tail, line.as_bytes()).expect("room");
        regs.r[0] = tail;
        super::init_store(&mut os, &mut regs).expect("filled");
        let last = APPLICATION + crate::testkit::SLOT_BYTES - 4;
        assert_eq!(os.read_word(APPLICATION).ok(), Some(word));
        assert_eq!(os.read_word(last).ok(), Some(word), "to the slot's end");
    }
}
