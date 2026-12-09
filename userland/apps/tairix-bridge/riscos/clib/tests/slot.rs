//! The heap past its end and the slot, held to what the same probe programs
//! recorded on RISC OS 5.30. A heap ends where `_kernel_init` was told the
//! workspace does. A client whose stubs let the library move its slot has
//! it grown in the desktop, through the procedure the client registered or
//! the library's own, and put back as the program ends; C's heap grows it as
//! RISC OS 5.30's grew !Hopper's.

mod common;

use common::{
    program, run_launched, run_launched_with, run_program, Build, Probe, EXTENSION_STACK,
    PRELUDE_ERROR,
};
use std::fmt::Write;

use tairix_riscos_filing::session::disc_file;
use tairix_riscos_kernel::memory::layout::APPLICATION;

/// The slot a desktop program is launched with.
const SMALL: u32 = 512 << 10;
/// The slot's end that gives.
const SMALL_END: u32 = APPLICATION + SMALL;
/// The page the slot grows by.
const PAGE: u32 = 0x1000;
/// Where the procedure's calls are logged: their count, then 32 bytes each.
const PROCEDURE_LOG: u32 = 4416;
/// The out area's word a slot-reading error handler keeps the application
/// space's end in.
const SPACE_ON_ERROR: u32 = 72;

/// Allocation past a heap `_kernel_init` was told ends &40000 above the workspace, a slot-extension procedure registered and logging any call; the heap's pointer and limit read where these statics keep them, &74 and &2E0.
const SLOT: &str = r"
LDR r1, Lclr
ADD r2, r1, #&1000
MOV r3, #0
.clrl STR r3, [r1], #4
CMP r1, r2
BLT clrl
LDR r12, Lkst
LDR r1, [r12, #&74]
STR r1, [r11, #0]
LDR r1, [r12, #&2E0]
STR r1, [r11, #4]
LDR r0, Lmye
BL kvec+4*46
STR r0, [r11, #8]
LDR r0, Lmye
BL kvec+4*46
STR r0, [r11, #12]
MOV r0, #&10000
ADD r1, r11, #20
BL kvec+4*26
STR r0, [r11, #16]
LDR r12, Lkst
LDR r1, [r12, #&74]
STR r1, [r11, #24]
LDR r1, [r12, #&2E0]
STR r1, [r11, #28]
MOV r0, #&10000
ADD r1, r11, #36
BL kvec+4*26
STR r0, [r11, #32]
LDR r12, Lkst
LDR r1, [r12, #&74]
STR r1, [r11, #40]
LDR r1, [r12, #&2E0]
STR r1, [r11, #44]
MOV r0, #100
ADD r1, r11, #52
BL kvec+4*26
STR r0, [r11, #48]
LDR r12, Lkst
LDR r1, [r12, #&74]
STR r1, [r11, #56]
LDR r1, [r12, #&2E0]
STR r1, [r11, #60]
B tail
.Lclr DCD res+2048
.Lkst DCD kstat
.Lmye DCD myext
.myext LDR r12, Lelog
LDR r2, [r12]
ADD r3, r12, #4
ADD r3, r3, r2, LSL #5
STMIA r3, {r0, r1, r10, r11, r13, r14}
ADD r2, r2, #1
STR r2, [r12]
MOV r2, #0
CMP r2, #0
MOVEQ r0, #0
MOVEQ pc, r14
LDR r12, Lkst3
LDR r2, [r12, #&2E0]
STR r2, [r1]
STR r2, [r3, #24]
MOV pc, r14
.Lelog DCD res+4416
.Lkst3 DCD kstat
.Lwsend DCD ws+&40000
";

#[test]
fn alloc_past_the_heap_gets_what_is_left_and_asks_no_procedure_outside_the_desktop() {
    let text = program(&Build::trapping(SLOT)).replacen("MOV r4, r0\n", "LDR r4, Lwsend\n", 1);
    let probe = run_program(&text, "Run HostFS:$.CTest probe args", &[]);
    let [heap, limit, before, registered] = [0, 4, 8, 12].map(|at| probe.out(at));
    assert_eq!(heap, probe.word(4) + 0x1000 + EXTENSION_STACK);
    assert_eq!(limit, probe.word(4) + 0x4_0000);
    assert_eq!(before, 0, "no procedure registered at first");
    assert_ne!(registered, 0, "the one registered answered back");
    assert_eq!(
        [probe.out(16), probe.out(20)],
        [(limit - heap) / 4, heap],
        "all that was left"
    );
    assert_eq!([probe.out(24), probe.out(28)], [limit, limit]);
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [0, 0],
        "nothing left: no block"
    );
    assert_eq!(probe.word(4416), 0, "the procedure never asked");
}

/// In the desktop too the heap of a client whose stubs do not let the
/// library move its slot ends at the slot's end: RISC OS 5.30's library, a
/// task's or not, got what was left past it and asked no procedure.
#[test]
fn in_the_desktop_alloc_past_the_heap_gets_what_is_left_and_extends_no_slot() {
    let probe = run_launched(
        &program(&Build::trapping(SLOT)),
        "Run HostFS:$.CTest probe args",
        SMALL,
    );
    let heap = probe.word(4) + 0x1000 + EXTENSION_STACK;
    let second = heap + 0x4_0000;
    assert_eq!([probe.out(16), probe.out(20)], [0x1_0000, heap], "in full");
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [(APPLICATION + SMALL - second) / 4, second],
        "what was left, to the slot's end"
    );
    assert_eq!([probe.out(48), probe.out(52)], [0, 0], "then nothing");
    assert_eq!(probe.word(4416), 0, "the procedure never asked");
}

/// [`SLOT`] with no procedure registered.
fn unregistered() -> String {
    let text = SLOT.replace("LDR r0, Lmye\nBL kvec+4*46\n", "MOV r0, #0\n");
    assert_eq!(
        text.matches("MOV r0, #0\n").count(),
        2,
        "both registrations gone"
    );
    text
}

/// [`SLOT`] with `procedure` in place of the one it registers.
fn with_procedure(procedure: &str) -> String {
    let start = SLOT.find(".myext ").expect("the procedure");
    let end = SLOT.find(".Lelog ").expect("its log's address");
    [&SLOT[..start], procedure, &SLOT[end..]].concat()
}

/// `body` built for a client whose stubs let the library move its slot,
/// `_kernel_init` told the workspace ends &40000 past its start where
/// `small`.
fn managed(body: &str, small: bool) -> String {
    let text = program(&Build {
        slot_managed: true,
        ..Build::trapping(body)
    });
    if small {
        text.replacen("MOV r4, r0\n", "LDR r4, Lwsend\n", 1)
    } else {
        text
    }
}

/// `text` run in a context launched with a [`SMALL`] slot.
fn launched(text: &str) -> Probe {
    run_launched(text, "Run HostFS:$.CTest probe args", SMALL)
}

/// Where the heap starts: past the root chunk and the extension stack.
fn heap_start(probe: &Probe) -> u32 {
    probe.word(4) + 0x1000 + EXTENSION_STACK
}

/// The `n`th call the procedure logged: R0, R1, SL, FP, SP and LR, then
/// the size it answered and the start it gave, where it records them.
fn procedure_call(probe: &Probe, n: u32) -> [u32; 8] {
    let words = probe.words(PROCEDURE_LOG + 4 + 32 * n, 8);
    std::array::from_fn(|k| words[k])
}

/// The slot's end after growing to cover `end`, in whole pages.
const fn grown_to(end: u32) -> u32 {
    end.next_multiple_of(PAGE)
}

/// The first `_kernel_alloc` of the scenario: what is left but 100 words,
/// the heap's pointer and limit read where these statics keep them.
const LEAVING_100: &str = "LDR r12, Lkst\nLDR r0, [r12, #&2E0]\nLDR r1, [r12, #&74]\nSUB r0, r0, r1\nMOV r0, r0, LSR #2\nSUB r0, r0, #100\nADD r1, r11, #20\n";

#[test]
fn the_library_grows_a_slot_the_heap_ends_at_by_what_the_heap_lacks() {
    let probe = launched(&managed(&unregistered(), false));
    let heap = heap_start(&probe);
    assert_eq!([probe.out(16), probe.out(20)], [0x1_0000, heap]);
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [0x1_0000, heap + 0x4_0000],
        "in full, from where the heap had got to"
    );
    assert_eq!(
        probe.out(44),
        grown_to(heap + 0x8_0000),
        "the slot grown to it"
    );
    assert_eq!(
        [probe.out(48), probe.out(52)],
        [0x800, heap + 0x8_0000],
        "the least block, the slot grown again"
    );
    assert_eq!(probe.out(60), grown_to(heap + 0x8_2000));
    assert_eq!(probe.word(PROCEDURE_LOG), 0);
}

#[test]
fn a_registered_procedure_is_asked_for_the_whole_request_and_giving_nothing_leaves_what_is_left() {
    let body = SLOT.replacen("LDR r12, Lkst\n", "STR r11, [r11, #64]\nLDR r12, Lkst\n", 1);
    let probe = launched(&managed(&body, false));
    let heap = heap_start(&probe);
    let second = heap + 0x4_0000;
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [(SMALL_END - second) / 4, second],
        "what was left, to the slot's end"
    );
    assert_eq!(
        [probe.out(40), probe.out(44)],
        [SMALL_END, SMALL_END],
        "the heap where it was"
    );
    assert_eq!([probe.out(48), probe.out(52)], [0, 0], "then nothing");
    assert_eq!(probe.word(PROCEDURE_LOG), 2);
    let (caller_limit, caller_stack) = (probe.word(128 + 40), probe.word(128 + 48));
    for (n, bytes) in [(0, 0x4_0000), (1, 0x2000)] {
        let [r0, r1, sl, fp, sp, ..] = procedure_call(&probe, n);
        assert_eq!(r0, bytes, "call {n}: the whole request's bytes");
        assert_eq!(
            [r1, sp],
            [caller_stack - 16, caller_stack - 16],
            "call {n}: the start's word at SP"
        );
        assert_eq!(
            [sl, fp],
            [caller_limit, probe.out(64)],
            "call {n}: the caller's SL and FP"
        );
    }
}

#[test]
fn a_heap_ending_below_the_slot_s_end_gives_what_is_left_then_grows_past_the_slot_s_end() {
    let probe = launched(&managed(&unregistered(), true));
    let heap = heap_start(&probe);
    let limit = probe.word(4) + 0x4_0000;
    assert_eq!(
        [probe.out(16), probe.out(20)],
        [(limit - heap) / 4, heap],
        "what was left"
    );
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [0x1_0000, SMALL_END],
        "from the slot's end, the heap empty"
    );
    assert_eq!(probe.out(44), SMALL_END + 0x4_0000);
    assert_eq!(
        [probe.out(48), probe.out(52)],
        [0x800, SMALL_END + 0x4_0000]
    );
    assert_eq!(
        probe.out(60),
        grown_to(SMALL_END + 0x4_2000),
        "on from there"
    );
}

#[test]
fn a_small_remainder_at_the_slot_s_end_is_grown_past_for_the_whole_block() {
    let body = unregistered()
        .replacen("MOV r0, #&10000\nADD r1, r11, #20\n", LEAVING_100, 1)
        .replacen(
            "MOV r0, #&10000\nADD r1, r11, #36\n",
            "MOV r0, #100\nADD r1, r11, #36\n",
            1,
        );
    let probe = launched(&managed(&body, false));
    let top = SMALL_END - 400;
    assert_eq!(probe.out(20), heap_start(&probe));
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [0x800, top],
        "the least block, in full"
    );
    assert_eq!(probe.out(44), grown_to(top + 0x2000));
    assert_eq!([probe.out(48), probe.out(52)], [0x800, top + 0x2000]);
}

#[test]
fn a_small_remainder_below_the_slot_s_end_is_given_before_the_slot_grows() {
    let body = unregistered()
        .replacen("MOV r0, #&10000\nADD r1, r11, #20\n", LEAVING_100, 1)
        .replacen(
            "MOV r0, #&10000\nADD r1, r11, #36\n",
            "MOV r0, #100\nADD r1, r11, #36\n",
            1,
        );
    let probe = launched(&managed(&body, true));
    let limit = probe.word(4) + 0x4_0000;
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [100, limit - 400],
        "the 100 words left"
    );
    assert_eq!(
        [probe.out(48), probe.out(52)],
        [0x800, SMALL_END],
        "then past the slot's end"
    );
    assert_eq!(probe.out(60), SMALL_END + 0x2000);
}

#[test]
fn a_request_the_free_pool_cannot_meet_gets_what_is_left_and_the_next_grows_the_slot() {
    let body = unregistered().replacen(
        "MOV r0, #&10000\nADD r1, r11, #36\n",
        "MOV r0, #&4000000\nADD r1, r11, #36\n",
        1,
    );
    let probe = launched(&managed(&body, false));
    let second = heap_start(&probe) + 0x4_0000;
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [(SMALL_END - second) / 4, second]
    );
    assert_eq!(probe.out(44), SMALL_END, "the slot as it was");
    assert_eq!([probe.out(48), probe.out(52)], [0x800, SMALL_END]);
    assert_eq!(probe.out(60), SMALL_END + 0x2000);
}

/// A procedure growing the slot by what it is asked for itself, the start
/// it gives the slot's end, its answer and start logged after its call.
const GROWING: &str = r#"
.myext LDR r12, Lelog
LDR r2, [r12]
ADD r3, r12, #4
ADD r3, r3, r2, LSL #5
STMIA r3, {r0, r1, r10, r11, r13, r14}
ADD r2, r2, #1
STR r2, [r12]
STMFD r13!, {r4, r5, r6, r14}
MOV r4, r0
MOV r5, r1
MOV r6, r3
MOV r0, #14
MOV r1, #0
MOV r2, #0
MOV r3, #0
SWI "XOS_ChangeEnvironment"
MOV r3, r1
ADD r0, r3, r4
SUB r0, r0, #&8000
MVN r1, #0
STMFD r13!, {r3}
SWI "XWimp_SlotSize"
LDMFD r13!, {r3}
ADD r0, r0, #&8000
SUBS r0, r0, r3
MOVLT r0, #0
STR r3, [r5]
STR r0, [r6, #24]
STR r3, [r6, #28]
LDMFD r13!, {r4, r5, r6, pc}
"#;

/// A procedure giving a block of the RMA as big as it is asked for, its
/// answer and the block logged after its call.
const FROM_THE_RMA: &str = r#"
.myext LDR r12, Lelog
LDR r2, [r12]
ADD r3, r12, #4
ADD r3, r3, r2, LSL #5
STMIA r3, {r0, r1, r10, r11, r13, r14}
ADD r2, r2, #1
STR r2, [r12]
STMFD r13!, {r4, r5, r6, r14}
MOV r4, r0
MOV r5, r1
MOV r6, r3
MOV r0, #6
MOV r3, r4
SWI "XOS_Module"
MOVVS r0, #0
MOVVS r2, #0
MOVVC r0, r4
STR r2, [r5]
STR r0, [r6, #24]
STR r2, [r6, #28]
LDMFD r13!, {r4, r5, r6, pc}
"#;

#[test]
fn memory_a_procedure_gives_at_the_heap_s_end_joins_the_heap() {
    let probe = launched(&managed(&with_procedure(GROWING), false));
    let heap = heap_start(&probe);
    assert_eq!(probe.word(PROCEDURE_LOG), 1, "asked once");
    let [asked, .., got, start] = procedure_call(&probe, 0);
    assert_eq!([asked, got, start], [0x4_0000, 0x4_0000, SMALL_END]);
    assert_eq!(
        [probe.out(32), probe.out(36), probe.out(44)],
        [0x1_0000, heap + 0x4_0000, SMALL_END + 0x4_0000],
        "in full from where the heap had got to, the heap ending past the memory given"
    );
    assert_eq!(
        [probe.out(48), probe.out(52)],
        [0x800, heap + 0x8_0000],
        "then within it"
    );
}

#[test]
fn memory_a_procedure_gives_elsewhere_becomes_the_heap_and_the_request_takes_what_was_left() {
    let probe = launched(&managed(&with_procedure(FROM_THE_RMA), false));
    let second = heap_start(&probe) + 0x4_0000;
    let [asked, .., got, block] = procedure_call(&probe, 0);
    assert_eq!([asked, got], [0x4_0000, 0x4_0000]);
    assert_ne!(block, 0, "the RMA gave its block");
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [(SMALL_END - second) / 4, second],
        "what was left of the heap"
    );
    assert_eq!(
        [probe.out(40), probe.out(44)],
        [block, block + 0x4_0000],
        "the block the heap now"
    );
    assert_eq!([probe.out(48), probe.out(52)], [0x800, block]);
    assert_eq!(probe.word(PROCEDURE_LOG), 1);
}

#[test]
fn memory_a_procedure_gives_past_a_heap_ending_below_the_slot_s_end_leaves_the_heap_s_last_words_to_the_request(
) {
    let probe = launched(&managed(&with_procedure(GROWING), true));
    let heap = heap_start(&probe);
    let limit = probe.word(4) + 0x4_0000;
    assert_eq!(
        [probe.out(16), probe.out(20)],
        [(limit - heap) / 4, heap],
        "what was left, though the procedure gave memory"
    );
    assert_eq!(
        [probe.out(24), probe.out(28)],
        [SMALL_END, SMALL_END + 0x4_0000]
    );
    assert_eq!([probe.out(32), probe.out(36)], [0x1_0000, SMALL_END]);
    assert_eq!(
        [probe.out(48), probe.out(52)],
        [0x800, SMALL_END + 0x4_0000]
    );
    assert_eq!(probe.word(PROCEDURE_LOG), 2);
    let [asked, .., got, start] = procedure_call(&probe, 1);
    assert_eq!([asked, got, start], [0x2000, 0x2000, SMALL_END + 0x4_0000]);
}

#[test]
fn outside_the_desktop_no_procedure_is_asked_and_the_heap_ends_where_it_ends() {
    let text = managed(SLOT, true);
    let probe = run_program(&text, "Run HostFS:$.CTest probe args", &[]);
    let limit = probe.word(4) + 0x4_0000;
    assert_eq!(probe.out(16), (limit - heap_start(&probe)) / 4);
    assert_eq!([probe.out(32), probe.out(48)], [0, 0]);
    assert_eq!(probe.word(PROCEDURE_LOG), 0);
}

#[test]
fn a_size_whose_bytes_wrap_to_fit_is_answered_whole() {
    for (asked, moved) in [
        (0x4000_0001_u32, 4_u32),
        (0x3FFF_FFFF, 0u32.wrapping_sub(4)),
    ] {
        let body = unregistered().replacen(
            "MOV r0, #&10000\nADD r1, r11, #36\n",
            "LDR r0, Lhuge\nADD r1, r11, #36\n",
            1,
        ) + &format!(".Lhuge DCD &{asked:X}\n");
        let probe = launched(&managed(&body, false));
        let second = heap_start(&probe) + 0x4_0000;
        assert_eq!(
            [probe.out(32), probe.out(36)],
            [asked, second],
            "&{asked:X}"
        );
        assert_eq!(
            probe.out(40),
            second.wrapping_add(moved),
            "&{asked:X}: the bytes wrapped"
        );
        assert_eq!(probe.out(44), SMALL_END, "&{asked:X}: nothing grown");
    }
}

/// A command reading what `Wimp_SlotSize` gives as the slot, the memory
/// limit and the application space's end once the program has ended, into
/// `HostFS:$.After`.
const READ_AFTER: &[u8] = b"10 SYS \"Wimp_SlotSize\",-1,-1 TO s%:SYS \"OS_GetEnv\" TO ,m%\n\
20 SYS \"OS_ChangeEnvironment\",14 TO ,a%\n\
30 F%=OPENOUT\"HostFS:$.After\":BPUT#F%,STR$~s%:BPUT#F%,STR$~m%:BPUT#F%,STR$~a%:CLOSE#F%\n";

/// The three words [`READ_AFTER`] left on `probe`'s disc.
fn read_after(probe: &Probe) -> [u32; 3] {
    let after = disc_file(&probe.disc, "After").expect("read after the end");
    let mut lines = std::str::from_utf8(&after).expect("text").lines();
    std::array::from_fn(|_| {
        u32::from_str_radix(lines.next().expect("a line").trim(), 16).expect("hex")
    })
}

/// `text` run from an Obey file that reads the slot, memory limit and
/// application space once it has ended: what the probe left, and those.
fn ended(text: &str) -> (Probe, [u32; 3]) {
    let obey: &[u8] = b"Run HostFS:$.CTest probe args\nBASIC -quit HostFS:$.ReadAfter\n";
    let probe = run_launched_with(
        text,
        "Run HostFS:$.Go",
        SMALL,
        &[("Go,feb", obey), ("ReadAfter,fff", READ_AFTER)],
    );
    let read = read_after(&probe);
    (probe, read)
}

/// `body` growing the slot, then ended by `ending` in place of the kit's
/// `_kernel_exit`, for a client whose stubs let the library move its slot.
fn ending_with(ending: &str) -> String {
    program(&Build {
        slot_managed: true,
        extra: ending,
        ..Build::plain(&unregistered())
    })
    .replacen("LDR pc, Lexit\n", "B ending\n", 1)
}

#[test]
fn the_end_puts_the_slot_back_as_it_was_at_init() {
    for (end, ending) in [
        ("_kernel_exit", ".ending LDR pc, Lexit\n"),
        (
            "the program's own OS_Exit",
            ".ending MOV r0, #0\nLDR r1, Labex\nMOV r2, #7\nSWI \"OS_Exit\"\n.Labex DCD &58454241\n",
        ),
    ] {
        let (probe, read) = ended(&ending_with(ending));
        assert!(probe.out(60) > SMALL_END, "{end}: the slot grown first");
        assert_eq!(read, [SMALL, SMALL_END, SMALL_END], "{end}");
    }
}

/// A chained command runs in the slot as the program grew it, the memory
/// limit as it was at init: RISC OS 5.30's library put back the limit, not
/// the slot.
/// The application space's end and the memory limit saved to
/// `HostFS:$.UpEnd` as a new application's upcall returns, then the
/// program ended.
const UPCALLED: &str = r#"
.ending MOV r0, #256
SWI "XOS_UpCall"
MOV r0, #14
MOV r1, #0
MOV r2, #0
MOV r3, #0
SWI "XOS_ChangeEnvironment"
ADR r4, upcalled
STR r1, [r4]
SWI "OS_GetEnv"
STR r1, [r4, #4]
MOV r0, #10
ADR r1, nupcalled
LDR r2, Ltype
ADD r5, r4, #8
SWI "XOS_File"
LDR pc, Lexit
.upcalled DCD 0
DCD 0
.nupcalled EQUS "HostFS:$.UpEnd"
EQUB 0
ALIGN
"#;

#[test]
fn a_new_application_s_upcall_puts_the_slot_back_as_it_comes() {
    let probe = launched(&ending_with(UPCALLED));
    assert!(probe.out(60) > SMALL_END, "the slot grown first");
    let saved = disc_file(&probe.disc, "UpEnd").expect("saved past the upcall");
    let words: Vec<u32> = saved
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&word| u32::from_le_bytes(word))
        .collect();
    assert_eq!(
        words,
        [SMALL_END, SMALL_END],
        "the space's end and the limit"
    );
}

#[test]
fn a_chained_command_runs_in_the_slot_grown() {
    let ending = ".ending ADR r0, chained\nMOV r1, #1\nBL kvec+4*22\nLDR pc, Lexit\n\
                  .chained EQUS \"BASIC -quit HostFS:$.ReadAfter\"\nEQUB 0\nALIGN\n";
    let probe = run_launched_with(
        &ending_with(ending),
        "Run HostFS:$.CTest probe args",
        SMALL,
        &[("ReadAfter,fff", READ_AFTER)],
    );
    assert_eq!(read_after(&probe), [SMALL, SMALL_END, probe.out(60)]);
}

/// [`PRELUDE_ERROR`] keeping the application space's end as its handler
/// meets the error.
fn space_reading_prelude() -> String {
    let read = format!(
        "BLT mh\nMOV r0, #14\nMOV r1, #0\nMOV r2, #0\nMOV r3, #0\nSWI \"XOS_ChangeEnvironment\"\n\
         LDR r11, Lres4\nSTR r1, [r11, #{}]\nB tail\n",
        400 + SPACE_ON_ERROR
    );
    let prelude = PRELUDE_ERROR.replacen("BLT mh\nB tail\n", &read, 1);
    assert_ne!(prelude, PRELUDE_ERROR, "the handler's end found");
    prelude
}

#[test]
fn an_error_ending_the_program_meets_its_parent_with_the_slot_put_back() {
    let prelude = space_reading_prelude();
    for (end, ending) in [
        (
            "_kernel_raise_error",
            "ADR r0, eblk\nBL kvec+4*47\nB tail\n.eblk DCD &1234\nEQUS \"raised\"\nEQUB 0\nALIGN\n",
        ),
        (
            "an uncaught trap",
            "MOV r0, #&80000000\nLDR r1, [r0, #-4]\nB tail\n",
        ),
    ] {
        let body = unregistered().replacen(
            "STR r1, [r11, #60]\nB tail\n",
            &format!("STR r1, [r11, #60]\n{ending}"),
            1,
        );
        let text = program(&Build {
            prelude: &prelude,
            slot_managed: true,
            ..Build::plain(&body)
        });
        let probe = launched(&text);
        assert_eq!(
            probe.path(),
            0x50,
            "{end}: its error met the parent's handler"
        );
        assert!(probe.out(60) > SMALL_END, "{end}: the slot grown first");
        assert_eq!(probe.out(SPACE_ON_ERROR), SMALL_END, "{end}");
    }
}

#[test]
fn the_end_puts_back_the_memory_limit_as_it_was_at_init() {
    let lowering = "MOV r0, #0\nLDR r1, Llow\nMOV r2, #0\nMOV r3, #0\nSWI \"XOS_ChangeEnvironment\"\nB tail\n.Llow DCD &80000\n";
    let (_, read) = ended(&program(&Build::plain(lowering)));
    assert_eq!(read, [SMALL, SMALL_END, SMALL_END]);
}

/// `text`, a C program's, with chunk 5 in its stubs: a vector of 63 entries
/// and their table at `c5vec`.
fn with_chunk_5(text: &str) -> String {
    let stubs = " DCD 5:DCD c5vec:DCD c5vec+4*63:DCD 0:DCD 0:DCD -1\n";
    assert_eq!(text.matches(" DCD -1\n").count(), 1, "the stubs' end");
    let layout = "statend=cstat+&B48:c5vec=statend:res=c5vec+4*126:";
    let text = text.replacen(" DCD -1\n", stubs, 1);
    let laid = text.replacen("statend=cstat+&B48:res=statend:", layout, 1);
    assert_ne!(laid, text, "the layout's statics");
    laid
}

/// The C library's `exit` and `_Exit` put the slot back as the kernel's
/// exits do: RISC OS 5.30's ended through its exit handler either way.
#[test]
fn the_c_library_s_exits_put_the_slot_back() {
    for (end, ending) in [
        ("exit", ".ending MOV r0, #5\nBL cvec+4*19\nLDR pc, Lexit\n"),
        (
            "_Exit",
            ".ending MOV r0, #3\nBL c5vec+4*62\nLDR pc, Lexit\n",
        ),
    ] {
        let body = unregistered();
        let text = program(&Build {
            slot_managed: true,
            extra: ending,
            ..Build::c(&body)
        })
        .replacen("LDR pc, Lexit\n", "B ending\n", 1);
        let (probe, read) = ended(&with_chunk_5(&text));
        assert!(probe.out(60) > SMALL_END, "{end}: the slot grown first");
        assert_eq!(read, [SMALL, SMALL_END, SMALL_END], "{end}");
    }
}

/// A memory limit below the slot's end is lifted to it for the slot to
/// grow, then put back: RISC OS 5.30's library, its client's limit lowered
/// by &8000 before `LibInit`, grew the slot past the end with the limit
/// left lowered, and put both back at the end.
#[test]
fn a_memory_limit_below_the_slot_s_end_is_lifted_for_the_slot_to_grow() {
    let lowered = SMALL_END - 0x8000;
    let prelude = format!(
        "\nMOV r0, #0\nLDR r1, Llowered\nMOV r2, #0\nMOV r3, #0\nSWI \"XOS_ChangeEnvironment\"\n\
         B lowered\n.Llowered DCD &{lowered:X}\n.lowered"
    );
    let text = program(&Build {
        prelude: &prelude,
        slot_managed: true,
        ..Build::plain(&unregistered())
    });
    let (probe, read) = ended(&text);
    let second = heap_start(&probe) + 0x4_0000;
    assert_eq!(
        [probe.out(32), probe.out(36)],
        [(lowered - second) / 4, second],
        "what was left, to the lowered limit"
    );
    assert_eq!(
        [probe.out(48), probe.out(52), probe.out(60)],
        [0x800, SMALL_END, SMALL_END + 0x2000],
        "past the slot's end"
    );
    assert_eq!(read, [SMALL - 0x8000, lowered, SMALL_END], "both put back");
}

/// The sizes !Hopper asks `malloc` for as it starts, in turn, as RISC OS
/// 5.30's library was recorded given them.
const HOPPER_SIZES: [u32; 158] = [
    0x35E, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710, 0x2710,
    0x2710, 0x2710, 0x2710, 0x24, 0x6, 0x5, 0x4, 0xB, 0xA, 0x9, 0xC, 0xB, 0xA, 0x1, 0x1, 0x1, 0x1,
    0x1, 0x1, 0x1, 0x2, 0x2, 0x2, 0x2, 0x3, 0x2, 0x3, 0x2, 0x2, 0xC, 0xB, 0xB, 0x4, 0x4, 0x4, 0xC,
    0x6, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0xC, 0xB, 0xB, 0x6, 0x2, 0x2, 0xB, 0x2, 0x2, 0x2,
    0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0xA, 0xB, 0xB, 0xF, 0x7, 0x5, 0x8, 0xA, 0x2, 0x2, 0x2, 0x2, 0x2,
    0x2, 0x2, 0x2, 0x7, 0xB, 0x1, 0xB, 0x9, 0xA, 0x2, 0x1, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2,
    0x7, 0xB, 0xB, 0x1, 0x2, 0x1, 0x1, 0x4, 0x2, 0xA, 0x2, 0x2, 0x2, 0x2, 0x2, 0x2, 0x5, 0xB, 0xB,
    0xB, 0x1, 0x1, 0x1, 0x7, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x2, 0xD, 0xB, 0xB, 0xB, 0x8,
    0xC308, 0xC88, 0x8988, 0x5788, 0x2588, 0xC08, 0x648, 0x2810, 0x14100, 0x180, 0x4BC, 0x394,
    0x19976, 0x10C1C, 0xD8A8, 0x1198,
];

/// What RISC OS 5.30's library answered each of [`HOPPER_SIZES`] with in a
/// desktop program of 600K: the block, the heap's next free byte and its end
/// after it, and the slot.
const GENUINE: [[u32; 4]; 158] = [
    [0xD018, 0xEDC8, 0x9E000, 0x96000],
    [0xD380, 0x114E8, 0x9E000, 0x96000],
    [0xFA98, 0x13C08, 0x9E000, 0x96000],
    [0x121B0, 0x16328, 0x9E000, 0x96000],
    [0x148C8, 0x18A48, 0x9E000, 0x96000],
    [0x16FE0, 0x1B694, 0x9E000, 0x96000],
    [0x196F8, 0x1E514, 0x9E000, 0x96000],
    [0x1BE10, 0x213F4, 0x9E000, 0x96000],
    [0x1E528, 0x213F4, 0x9E000, 0x96000],
    [0x20C40, 0x269FC, 0x9E000, 0x96000],
    [0x23358, 0x269FC, 0x9E000, 0x96000],
    [0x25A70, 0x2C68C, 0x9E000, 0x96000],
    [0x28188, 0x2C68C, 0x9E000, 0x96000],
    [0x2A8A0, 0x32430, 0x9E000, 0x96000],
    [0x2CFB8, 0x32430, 0x9E000, 0x96000],
    [0x2F6D0, 0x32430, 0x9E000, 0x96000],
    [0x2F6FC, 0x32430, 0x9E000, 0x96000],
    [0x2F70C, 0x32430, 0x9E000, 0x96000],
    [0x2F71C, 0x32430, 0x9E000, 0x96000],
    [0x2F728, 0x32430, 0x9E000, 0x96000],
    [0x2F73C, 0x32430, 0x9E000, 0x96000],
    [0x2F750, 0x32430, 0x9E000, 0x96000],
    [0x2F764, 0x32430, 0x9E000, 0x96000],
    [0x2F778, 0x32430, 0x9E000, 0x96000],
    [0x2F78C, 0x32430, 0x9E000, 0x96000],
    [0x2F7A0, 0x32430, 0x9E000, 0x96000],
    [0x2F7AC, 0x32430, 0x9E000, 0x96000],
    [0x2F7B8, 0x32430, 0x9E000, 0x96000],
    [0x2F7C4, 0x32430, 0x9E000, 0x96000],
    [0x2F7D0, 0x32430, 0x9E000, 0x96000],
    [0x2F7DC, 0x32430, 0x9E000, 0x96000],
    [0x2F7E8, 0x32430, 0x9E000, 0x96000],
    [0x2F7F4, 0x32430, 0x9E000, 0x96000],
    [0x2F800, 0x32430, 0x9E000, 0x96000],
    [0x2F80C, 0x32430, 0x9E000, 0x96000],
    [0x2F818, 0x32430, 0x9E000, 0x96000],
    [0x2F824, 0x32430, 0x9E000, 0x96000],
    [0x2F830, 0x32430, 0x9E000, 0x96000],
    [0x2F83C, 0x32430, 0x9E000, 0x96000],
    [0x2F848, 0x32430, 0x9E000, 0x96000],
    [0x2F854, 0x32430, 0x9E000, 0x96000],
    [0x2F860, 0x32430, 0x9E000, 0x96000],
    [0x2F874, 0x32430, 0x9E000, 0x96000],
    [0x2F888, 0x32430, 0x9E000, 0x96000],
    [0x2F89C, 0x32430, 0x9E000, 0x96000],
    [0x2F8A8, 0x32430, 0x9E000, 0x96000],
    [0x2F8B4, 0x32430, 0x9E000, 0x96000],
    [0x2F8C0, 0x32430, 0x9E000, 0x96000],
    [0x2F8D4, 0x32430, 0x9E000, 0x96000],
    [0x2F8E4, 0x32430, 0x9E000, 0x96000],
    [0x2F8F0, 0x32430, 0x9E000, 0x96000],
    [0x2F8FC, 0x32430, 0x9E000, 0x96000],
    [0x2F908, 0x32430, 0x9E000, 0x96000],
    [0x2F914, 0x32430, 0x9E000, 0x96000],
    [0x2F920, 0x32430, 0x9E000, 0x96000],
    [0x2F92C, 0x32430, 0x9E000, 0x96000],
    [0x2F938, 0x32430, 0x9E000, 0x96000],
    [0x2F944, 0x32430, 0x9E000, 0x96000],
    [0x2F958, 0x32430, 0x9E000, 0x96000],
    [0x2F96C, 0x32430, 0x9E000, 0x96000],
    [0x2F980, 0x32430, 0x9E000, 0x96000],
    [0x2F990, 0x32430, 0x9E000, 0x96000],
    [0x2F99C, 0x32430, 0x9E000, 0x96000],
    [0x2F9A8, 0x32430, 0x9E000, 0x96000],
    [0x2F9BC, 0x32430, 0x9E000, 0x96000],
    [0x2F9C8, 0x32430, 0x9E000, 0x96000],
    [0x2F9D4, 0x32430, 0x9E000, 0x96000],
    [0x2F9E0, 0x32430, 0x9E000, 0x96000],
    [0x2F9EC, 0x32430, 0x9E000, 0x96000],
    [0x2F9F8, 0x32430, 0x9E000, 0x96000],
    [0x2FA04, 0x32430, 0x9E000, 0x96000],
    [0x2FA10, 0x32430, 0x9E000, 0x96000],
    [0x2FA1C, 0x32430, 0x9E000, 0x96000],
    [0x2FA28, 0x32430, 0x9E000, 0x96000],
    [0x2FA3C, 0x32430, 0x9E000, 0x96000],
    [0x2FA50, 0x32430, 0x9E000, 0x96000],
    [0x2FA64, 0x32430, 0x9E000, 0x96000],
    [0x2FA7C, 0x32430, 0x9E000, 0x96000],
    [0x2FA8C, 0x32430, 0x9E000, 0x96000],
    [0x2FA9C, 0x32430, 0x9E000, 0x96000],
    [0x2FAAC, 0x32430, 0x9E000, 0x96000],
    [0x2FAC0, 0x32430, 0x9E000, 0x96000],
    [0x2FACC, 0x32430, 0x9E000, 0x96000],
    [0x2FAD8, 0x32430, 0x9E000, 0x96000],
    [0x2FAE4, 0x32430, 0x9E000, 0x96000],
    [0x2FAF0, 0x32430, 0x9E000, 0x96000],
    [0x2FAFC, 0x32430, 0x9E000, 0x96000],
    [0x2FB08, 0x32430, 0x9E000, 0x96000],
    [0x2FB14, 0x32430, 0x9E000, 0x96000],
    [0x2FB20, 0x32430, 0x9E000, 0x96000],
    [0x2FB30, 0x32430, 0x9E000, 0x96000],
    [0x2FB44, 0x32430, 0x9E000, 0x96000],
    [0x2FB50, 0x32430, 0x9E000, 0x96000],
    [0x2FB64, 0x32430, 0x9E000, 0x96000],
    [0x2FB78, 0x32430, 0x9E000, 0x96000],
    [0x2FB8C, 0x32430, 0x9E000, 0x96000],
    [0x2FB98, 0x32430, 0x9E000, 0x96000],
    [0x2FBA4, 0x32430, 0x9E000, 0x96000],
    [0x2FBB0, 0x32430, 0x9E000, 0x96000],
    [0x2FBBC, 0x32430, 0x9E000, 0x96000],
    [0x2FBC8, 0x32430, 0x9E000, 0x96000],
    [0x2FBD4, 0x32430, 0x9E000, 0x96000],
    [0x2FBE0, 0x32430, 0x9E000, 0x96000],
    [0x2FBEC, 0x32430, 0x9E000, 0x96000],
    [0x2FBF8, 0x32430, 0x9E000, 0x96000],
    [0x2FC04, 0x32430, 0x9E000, 0x96000],
    [0x2FC14, 0x32430, 0x9E000, 0x96000],
    [0x2FC28, 0x32430, 0x9E000, 0x96000],
    [0x2FC3C, 0x32430, 0x9E000, 0x96000],
    [0x2FC48, 0x32430, 0x9E000, 0x96000],
    [0x2FC54, 0x32430, 0x9E000, 0x96000],
    [0x2FC60, 0x32430, 0x9E000, 0x96000],
    [0x2FC6C, 0x32430, 0x9E000, 0x96000],
    [0x2FC78, 0x32430, 0x9E000, 0x96000],
    [0x2FC84, 0x32430, 0x9E000, 0x96000],
    [0x2FC98, 0x32430, 0x9E000, 0x96000],
    [0x2FCA4, 0x32430, 0x9E000, 0x96000],
    [0x2FCB0, 0x32430, 0x9E000, 0x96000],
    [0x2FCBC, 0x32430, 0x9E000, 0x96000],
    [0x2FCC8, 0x32430, 0x9E000, 0x96000],
    [0x2FCD4, 0x32430, 0x9E000, 0x96000],
    [0x2FCE0, 0x32430, 0x9E000, 0x96000],
    [0x2FCF0, 0x32430, 0x9E000, 0x96000],
    [0x2FD04, 0x32430, 0x9E000, 0x96000],
    [0x2FD18, 0x32430, 0x9E000, 0x96000],
    [0x2FD2C, 0x32430, 0x9E000, 0x96000],
    [0x2FD38, 0x32430, 0x9E000, 0x96000],
    [0x2FD44, 0x32430, 0x9E000, 0x96000],
    [0x2FD50, 0x32430, 0x9E000, 0x96000],
    [0x2FD60, 0x32430, 0x9E000, 0x96000],
    [0x2FD6C, 0x32430, 0x9E000, 0x96000],
    [0x2FD78, 0x32430, 0x9E000, 0x96000],
    [0x2FD84, 0x32430, 0x9E000, 0x96000],
    [0x2FD90, 0x32430, 0x9E000, 0x96000],
    [0x2FD9C, 0x32430, 0x9E000, 0x96000],
    [0x2FDA8, 0x32430, 0x9E000, 0x96000],
    [0x2FDB4, 0x32430, 0x9E000, 0x96000],
    [0x2FDC0, 0x32430, 0x9E000, 0x96000],
    [0x2FDD8, 0x32430, 0x9E000, 0x96000],
    [0x2FDEC, 0x32430, 0x9E000, 0x96000],
    [0x2FE00, 0x32430, 0x9E000, 0x96000],
    [0x2FE14, 0x32430, 0x9E000, 0x96000],
    [0x2FE24, 0x42550, 0x9E000, 0x96000],
    [0x3C134, 0x42550, 0x9E000, 0x96000],
    [0x3CDC4, 0x4E654, 0x9E000, 0x96000],
    [0x45754, 0x4E654, 0x9E000, 0x96000],
    [0x4AEE4, 0x4E654, 0x9E000, 0x96000],
    [0x4D474, 0x4E654, 0x9E000, 0x96000],
    [0x4E084, 0x59604, 0x9E000, 0x96000],
    [0x4E6D4, 0x59604, 0x9E000, 0x96000],
    [0x50EEC, 0x71C74, 0x9E000, 0x96000],
    [0x64FF4, 0x71C74, 0x9E000, 0x96000],
    [0x6517C, 0x71C74, 0x9E000, 0x96000],
    [0x65640, 0x71C74, 0x9E000, 0x96000],
    [0x659DC, 0x900F8, 0x9E000, 0x96000],
    [0x7F35C, 0x900F8, 0x9E000, 0x96000],
    [0x8FF80, 0xB3694, 0xB4000, 0xAC000],
    [0x9D830, 0xB3694, 0xB4000, 0xAC000],
];

/// Each of [`HOPPER_SIZES`] asked of `malloc` in turn: its block, the heap's
/// pointer and limit, and the slot after each, kept from `res+2048`, sixteen
/// bytes apiece.
const REPLAYED: &str = r#"
LDR r7, Lrecs
MOV r5, #0
.mloop LDR r12, Lsizes
LDR r0, [r12, r5, LSL #2]
BL cvec+4*68
STR r0, [r7]
LDR r12, Lkst
LDR r1, [r12, #&74]
STR r1, [r7, #4]
LDR r1, [r12, #&2E0]
STR r1, [r7, #8]
MVN r0, #0
MVN r1, #0
SWI "XWimp_SlotSize"
STR r0, [r7, #12]
ADD r7, r7, #16
ADD r5, r5, #1
CMP r5, #158
BLT mloop
B tail
.Lrecs DCD res+2048
.Lkst DCD kstat
.Lsizes DCD sizes
.sizes
"#;

#[test]
fn malloc_grows_the_heap_and_the_slot_as_it_grew_hopper_s() {
    let body = HOPPER_SIZES
        .iter()
        .fold(REPLAYED.to_owned(), |mut body, size| {
            writeln!(body, "DCD &{size:X}").expect("written");
            body
        });
    let text = program(&Build {
        slot_managed: true,
        ..Build::c(&body)
    });
    let probe = run_launched(&text, "Run HostFS:$.CTest probe args", 600 << 10);
    for (at, (size, genuine)) in (2048..).step_by(16).zip(HOPPER_SIZES.iter().zip(&GENUINE)) {
        let answered = [0, 4, 8, 12].map(|n| probe.word(at + n));
        assert_eq!(&answered, genuine, "malloc({size:#x}), recorded at {at}");
    }
}

/// The sizes !Hopper goes on to ask `malloc` for after [`HOPPER_SIZES`],
/// before its first poll, as RISC OS 5.30's library was recorded given them.
const HOPPER_LATER_SIZES: [u32; 9] = [
    0x4A96, 0x1230, 0x1E90, 0x26B7, 0x1B30, 0x187C, 0x187C, 0x187C, 0x100,
];

/// What RISC OS 5.30's library answered each of !Hopper's 167 requests
/// with, in a program started through `_main` as Hopper is, a stream open
/// from the sixteenth request to the hundred and forty-first: the block, the
/// block ending the heap, the bytes counted free, and the heap's pointer.
const STARTED: [[u32; 4]; 167] = [
    [0xD0D8, 0xEE64, 6692, 0xEE6C],
    [0xD440, 0x11584, 6692, 0x1158C],
    [0xFB58, 0x13CA4, 6692, 0x13CAC],
    [0x12270, 0x163C4, 6692, 0x163CC],
    [0x14988, 0x18AE4, 6692, 0x18AEC],
    [0x170A0, 0x1B6E4, 7940, 0x1B6EC],
    [0x197B8, 0x1E558, 9816, 0x1E560],
    [0x1BED0, 0x21438, 11800, 0x21440],
    [0x1E5E8, 0x21438, 1792, 0x21440],
    [0x20D00, 0x26A40, 13800, 0x26A48],
    [0x23418, 0x26A40, 3792, 0x26A48],
    [0x25B30, 0x2C6D0, 17472, 0x2C6D8],
    [0x28248, 0x2C6D0, 7464, 0x2C6D8],
    [0x2A960, 0x32474, 21420, 0x3247C],
    [0x2D078, 0x32474, 11412, 0x3247C],
    [0x32450, 0x32474, 11368, 0x3247C],
    [0x32440, 0x32474, 7248, 0x3247C],
    [0x32430, 0x32474, 7232, 0x3247C],
    [0x32424, 0x32474, 7220, 0x3247C],
    [0x32410, 0x32474, 7200, 0x3247C],
    [0x323FC, 0x32474, 7180, 0x3247C],
    [0x323E8, 0x32474, 7160, 0x3247C],
    [0x323D4, 0x32474, 7140, 0x3247C],
    [0x323C0, 0x32474, 7120, 0x3247C],
    [0x323AC, 0x32474, 7100, 0x3247C],
    [0x323A0, 0x32474, 7088, 0x3247C],
    [0x32394, 0x32474, 7076, 0x3247C],
    [0x32388, 0x32474, 7064, 0x3247C],
    [0x3237C, 0x32474, 7052, 0x3247C],
    [0x32370, 0x32474, 7040, 0x3247C],
    [0x32364, 0x32474, 7028, 0x3247C],
    [0x32358, 0x32474, 7016, 0x3247C],
    [0x3234C, 0x32474, 7004, 0x3247C],
    [0x32340, 0x32474, 6992, 0x3247C],
    [0x32334, 0x32474, 6980, 0x3247C],
    [0x32328, 0x32474, 6968, 0x3247C],
    [0x3231C, 0x32474, 6956, 0x3247C],
    [0x32310, 0x32474, 6944, 0x3247C],
    [0x32304, 0x32474, 6932, 0x3247C],
    [0x322F8, 0x32474, 6920, 0x3247C],
    [0x322EC, 0x32474, 6908, 0x3247C],
    [0x322D8, 0x32474, 6888, 0x3247C],
    [0x322C4, 0x32474, 6868, 0x3247C],
    [0x322B0, 0x32474, 6848, 0x3247C],
    [0x322A4, 0x32474, 6836, 0x3247C],
    [0x32298, 0x32474, 6824, 0x3247C],
    [0x3228C, 0x32474, 6812, 0x3247C],
    [0x32278, 0x32474, 6792, 0x3247C],
    [0x32268, 0x32474, 6776, 0x3247C],
    [0x3225C, 0x32474, 6764, 0x3247C],
    [0x32250, 0x32474, 6752, 0x3247C],
    [0x32244, 0x32474, 6740, 0x3247C],
    [0x32238, 0x32474, 6728, 0x3247C],
    [0x3222C, 0x32474, 6716, 0x3247C],
    [0x32220, 0x32474, 6704, 0x3247C],
    [0x32214, 0x32474, 6692, 0x3247C],
    [0x32208, 0x32474, 6680, 0x3247C],
    [0x321F4, 0x32474, 6660, 0x3247C],
    [0x321E0, 0x32474, 6640, 0x3247C],
    [0x321CC, 0x32474, 6620, 0x3247C],
    [0x321BC, 0x32474, 6604, 0x3247C],
    [0x321B0, 0x32474, 6592, 0x3247C],
    [0x321A4, 0x32474, 6580, 0x3247C],
    [0x32190, 0x32474, 6560, 0x3247C],
    [0x32184, 0x32474, 6548, 0x3247C],
    [0x32178, 0x32474, 6536, 0x3247C],
    [0x3216C, 0x32474, 6524, 0x3247C],
    [0x32160, 0x32474, 6512, 0x3247C],
    [0x32154, 0x32474, 6500, 0x3247C],
    [0x32148, 0x32474, 6488, 0x3247C],
    [0x3213C, 0x32474, 6476, 0x3247C],
    [0x32130, 0x32474, 6464, 0x3247C],
    [0x32124, 0x32474, 6452, 0x3247C],
    [0x32110, 0x32474, 6432, 0x3247C],
    [0x320FC, 0x32474, 6412, 0x3247C],
    [0x320E8, 0x32474, 6392, 0x3247C],
    [0x320D0, 0x32474, 6368, 0x3247C],
    [0x320C0, 0x32474, 6352, 0x3247C],
    [0x320B0, 0x32474, 6336, 0x3247C],
    [0x320A0, 0x32474, 6320, 0x3247C],
    [0x3208C, 0x32474, 6300, 0x3247C],
    [0x32080, 0x32474, 6288, 0x3247C],
    [0x32074, 0x32474, 6276, 0x3247C],
    [0x32068, 0x32474, 6264, 0x3247C],
    [0x3205C, 0x32474, 6252, 0x3247C],
    [0x32050, 0x32474, 6240, 0x3247C],
    [0x32044, 0x32474, 6228, 0x3247C],
    [0x32038, 0x32474, 6216, 0x3247C],
    [0x3202C, 0x32474, 6204, 0x3247C],
    [0x3201C, 0x32474, 6188, 0x3247C],
    [0x32008, 0x32474, 6168, 0x3247C],
    [0x31FFC, 0x32474, 6156, 0x3247C],
    [0x31FE8, 0x32474, 6136, 0x3247C],
    [0x31FD4, 0x32474, 6116, 0x3247C],
    [0x31FC0, 0x32474, 6096, 0x3247C],
    [0x31FB4, 0x32474, 6084, 0x3247C],
    [0x31FA8, 0x32474, 6072, 0x3247C],
    [0x31F9C, 0x32474, 6060, 0x3247C],
    [0x31F90, 0x32474, 6048, 0x3247C],
    [0x31F84, 0x32474, 6036, 0x3247C],
    [0x31F78, 0x32474, 6024, 0x3247C],
    [0x31F6C, 0x32474, 6012, 0x3247C],
    [0x31F60, 0x32474, 6000, 0x3247C],
    [0x31F54, 0x32474, 5988, 0x3247C],
    [0x31F48, 0x32474, 5976, 0x3247C],
    [0x31F38, 0x32474, 5960, 0x3247C],
    [0x31F24, 0x32474, 5940, 0x3247C],
    [0x31F10, 0x32474, 5920, 0x3247C],
    [0x31F04, 0x32474, 5908, 0x3247C],
    [0x31EF8, 0x32474, 5896, 0x3247C],
    [0x31EEC, 0x32474, 5884, 0x3247C],
    [0x31EE0, 0x32474, 5872, 0x3247C],
    [0x31ED4, 0x32474, 5860, 0x3247C],
    [0x31EC8, 0x32474, 5848, 0x3247C],
    [0x31EB4, 0x32474, 5828, 0x3247C],
    [0x31EA8, 0x32474, 5816, 0x3247C],
    [0x31E9C, 0x32474, 5804, 0x3247C],
    [0x31E90, 0x32474, 5792, 0x3247C],
    [0x31E84, 0x32474, 5780, 0x3247C],
    [0x31E78, 0x32474, 5768, 0x3247C],
    [0x31E6C, 0x32474, 5756, 0x3247C],
    [0x31E5C, 0x32474, 5740, 0x3247C],
    [0x31E48, 0x32474, 5720, 0x3247C],
    [0x31E34, 0x32474, 5700, 0x3247C],
    [0x31E20, 0x32474, 5680, 0x3247C],
    [0x31E14, 0x32474, 5668, 0x3247C],
    [0x31E08, 0x32474, 5656, 0x3247C],
    [0x31DFC, 0x32474, 5644, 0x3247C],
    [0x31DEC, 0x32474, 5628, 0x3247C],
    [0x31DE0, 0x32474, 5616, 0x3247C],
    [0x31DD4, 0x32474, 5604, 0x3247C],
    [0x31DC8, 0x32474, 5592, 0x3247C],
    [0x31DBC, 0x32474, 5580, 0x3247C],
    [0x31DB0, 0x32474, 5568, 0x3247C],
    [0x31DA4, 0x32474, 5556, 0x3247C],
    [0x31D98, 0x32474, 5544, 0x3247C],
    [0x31D8C, 0x32474, 5532, 0x3247C],
    [0x31D74, 0x32474, 5508, 0x3247C],
    [0x31D60, 0x32474, 5488, 0x3247C],
    [0x31D4C, 0x32474, 5468, 0x3247C],
    [0x31D38, 0x32474, 5448, 0x3247C],
    [0x31D28, 0x32474, 9528, 0x3247C],
    [0x3247C, 0x4259C, 25416, 0x425A4],
    [0x30798, 0x4259C, 22200, 0x425A4],
    [0x3E78C, 0x4E6A0, 36388, 0x4E6A8],
    [0x4711C, 0x4E6A0, 13972, 0x4E6A8],
    [0x4C8AC, 0x583F4, 44624, 0x583FC],
    [0x4EE3C, 0x583F4, 41536, 0x583FC],
    [0x31428, 0x583F4, 39920, 0x583FC],
    [0x4FA4C, 0x583F4, 29656, 0x583FC],
    [0x52264, 0x719B4, 51336, 0x719BC],
    [0x71834, 0x719B4, 50944, 0x719BC],
    [0x6636C, 0x719B4, 49724, 0x719BC],
    [0x66830, 0x719B4, 48800, 0x719BC],
    [0x719BC, 0x900C4, 68648, 0x900CC],
    [0x8B33C, 0xA5E1C, 89428, 0xA5E24],
    [0x9BF60, 0xB710C, 104_332, 0xB7114],
    [0x66BCC, 0xB710C, 99820, 0xB7114],
    [0x67D6C, 0xB710C, 80716, 0xB7114],
    [0x6C80C, 0xB710C, 76052, 0xB7114],
    [0x6DA44, 0xB710C, 68220, 0xB7114],
    [0xA9810, 0xB710C, 58300, 0xB7114],
    [0x6F8DC, 0xB710C, 51332, 0xB7114],
    [0xABED0, 0xB710C, 45056, 0xB7114],
    [0xAD754, 0xB710C, 38780, 0xB7114],
    [0xAEFD8, 0xB710C, 32504, 0xB7114],
    [0xB700C, 0xB710C, 32240, 0xB7114],
];

/// The slot and the heap's limit that program ended with on RISC OS 5.30.
const STARTED_SLOT: [u32; 2] = [0xB0000, 0xB8000];

/// [`HOPPER_SIZES`] and then [`HOPPER_LATER_SIZES`] asked of `malloc` by a
/// program started through `_main`, its stream opened and read after the
/// sixteenth and closed after the hundred and forty-first: each block, the
/// block ending the heap, the bytes counted free and the heap's pointer kept
/// from `res+2048`, sixteen bytes apiece; then the slot and the heap's limit.
const STARTED_LIKE_HOPPER: &str = r#"
ADR r0, clineh
ADR r1, mainh
BL cvec+4*18
B tail
.clineh EQUS "a"
EQUB 0
ALIGN
.mainh LDR r7, Lrecsh
MOV r5, #0
.hloop LDR r12, Lsizesh
LDR r0, [r12, r5, LSL #2]
BL cvec+4*68
STR r0, [r7]
LDR r12, Lcsth
LDR r1, [r12, #&3A8]
STR r1, [r7, #4]
LDR r1, [r12, #&3BC]
STR r1, [r7, #8]
LDR r12, Lksth
LDR r1, [r12, #&74]
STR r1, [r7, #12]
ADD r7, r7, #16
CMP r5, #15
BLEQ openh
CMP r5, #140
BLEQ closeh
ADD r5, r5, #1
CMP r5, #167
BLT hloop
MVN r0, #0
MVN r1, #0
SWI "XWimp_SlotSize"
STR r0, [r7], #4
LDR r12, Lksth
LDR r1, [r12, #&2E0]
STR r1, [r7], #4
B tail
.openh STMFD r13!, {r5, r7, r14}
ADR r0, fnameh
ADR r1, fmodeh
BL cvec+4*87
STR r0, fileh
BL cvec+4*101
LDMFD r13!, {r5, r7, pc}
.closeh STMFD r13!, {r5, r7, r14}
LDR r0, fileh
BL cvec+4*85
LDMFD r13!, {r5, r7, pc}
.fileh DCD 0
.Lrecsh DCD res+2048
.Lcsth DCD cstat
.Lksth DCD kstat
.Lsizesh DCD sizesh
.fnameh EQUS "HostFS:$.Mk"
EQUB 0
.fmodeh EQUS "r"
EQUB 0
ALIGN
.sizesh
"#;

#[test]
fn a_program_started_through_main_lays_its_heap_as_hopper_s_start_did() {
    let body = HOPPER_SIZES.iter().chain(&HOPPER_LATER_SIZES).fold(
        STARTED_LIKE_HOPPER.to_owned(),
        |mut body, size| {
            writeln!(body, "DCD &{size:X}").expect("written");
            body
        },
    );
    let text = program(&Build {
        slot_managed: true,
        ..Build::c(&body)
    });
    let probe = run_launched(&text, "Run HostFS:$.CTest probe args", 640 << 10);
    let mut at = 2048;
    for (k, genuine) in STARTED.iter().enumerate() {
        let answered = [0, 4, 8, 12].map(|n| probe.word(at + n));
        assert_eq!(&answered, genuine, "request {k}");
        at += 16;
    }
    assert_eq!(
        [probe.word(at), probe.word(at + 4)],
        STARTED_SLOT,
        "the slot grown"
    );
}
