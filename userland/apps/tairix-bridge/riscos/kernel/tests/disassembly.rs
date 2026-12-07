//! Debugger 2.08's disassembly: every case of the corpus disassembled by the
//! kernel's Debugger writes what genuine RISC OS 5.30's wrote, each remark
//! and phrase told by the kind its calibration case shows it to be, so the
//! module's words are never compared with RISC OS's.

use std::path::Path;
use std::sync::OnceLock;

use tairix_riscos_kernel::corpus::StillHost;
use tairix_riscos_kernel::debugger::corpus::{self, Case, Set, Written, CALIBRATION};
use tairix_riscos_kernel::memory::layout::RISC_OS_5;
use tairix_riscos_kernel::memory::policy::Ceiling;
use tairix_riscos_kernel::os::{Config, Fail, Kernel, Model, Regs};
use tairix_riscos_kernel::swi::chunk::DEBUGGER;
use tairix_riscos_kernel::swi::X;

fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/riscos5")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn uk_time() -> tairix_tz::Zone<'static> {
    static STORE: OnceLock<Vec<u8>> = OnceLock::new();
    static INFO: OnceLock<tairix_tz::ZoneInfo<'static>> = OnceLock::new();
    let bytes = STORE.get_or_init(|| tairix_tzcompile::compile().expect("the store compiles"));
    let info = INFO.get_or_init(|| tairix_tz::ZoneInfo::parse(bytes).expect("the store"));
    info.zone("Europe/London").expect("in the store")
}

fn kernel() -> Kernel {
    let config = Config {
        model: Model::RiscOs5 {
            layout: &RISC_OS_5,
            ceiling: Ceiling::derive(64 * 1024 * 1024),
        },
        memo_pages: 16,
        host: Box::new(StillHost),
        vdu: None,
        modules: &[],
        zone: uk_time(),
        desktop_font: tairix_riscos_kernel::desktop::DesktopFont::SHIPPED,
        desktop_screen: tairix_riscos_kernel::desktop::DesktopScreen::REFERENCE,
        pressure: &tairix_reclaim::pressure::Unpressured,
        log: &tairix_log::DiscardSink,
        cache_key: tairix_hash::HashSeed::UNKEYED,
        show: None,
        chips: None,
    };
    Kernel::new(config).expect("a kernel")
}

/// What the kernel's Debugger writes for `case`.
fn disassemble(kernel: &mut Kernel, case: &Case) -> Written {
    let mut os = kernel.os();
    let offset = match case.set {
        Set::A32 => 0,
        Set::Thumb => 1,
    };
    let mut regs = Regs::default();
    regs.r[0] = case.word;
    regs.r[1] = case.at;
    match os.perform(X | DEBUGGER | offset, &mut regs) {
        Ok(()) => {
            assert_eq!(regs.r[0], case.word, "{}: R0 is kept", case.spelt());
            assert_eq!(
                regs.r[2] as usize,
                os.read_vec(regs.r[1], 256)
                    .expect("the text")
                    .iter()
                    .position(|&b| b == 0)
                    .expect("terminated"),
                "{}: R2 is the length",
                case.spelt()
            );
            Ok(os
                .read_vec(regs.r[1], regs.r[2] as usize)
                .expect("the text"))
        }
        Err(Fail::Error(block)) => Err(os.read_word(block).expect("the error's number")),
        Err(Fail::Unwind(unwind)) => panic!("{}: unwound: {unwind:?}", case.spelt()),
    }
}

#[test]
fn every_case_is_disassembled_as_debugger_2_08_disassembles_it() {
    let recorded = corpus::recorded(&read("disassembled.txt")).expect("the answers");
    let cases = corpus::cases(&read("disassembly.txt")).expect("the cases");
    assert_eq!(
        recorded.iter().map(|(case, _)| *case).collect::<Vec<_>>(),
        cases,
        "the answers are the cases'"
    );
    let mut kernel = kernel();
    let mut differ = Vec::new();
    let mut messages: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for &(kind, case) in &CALIBRATION {
        match corpus::message(kind, case, &disassemble(&mut kernel, &case)) {
            Ok(message) if messages.iter().any(|(_, seen)| *seen == message) => {
                differ.push(format!(
                    "{}: the module's words for it are another kind's",
                    kind.name()
                ));
            }
            Ok(message) => messages.push((kind.name(), message)),
            Err(why) => differ.push(why),
        }
    }
    let mut pinned_seen = 0;
    for (case, answer) in &recorded {
        let spelt = case.spelt();
        let ours = disassemble(&mut kernel, case).map(|text| corpus::reduce(&text, &messages));
        let pinned = DELIBERATE
            .iter()
            .flat_map(|(_, cases)| cases.iter())
            .find(|(pinned, _)| *pinned == spelt);
        match pinned {
            Some((_, line)) => {
                pinned_seen += 1;
                if ours.as_deref() != Ok(*line) || answer.as_deref() == Ok(*line) {
                    differ.push(format!("{spelt}: pinned {line:?}, ours {ours:?}"));
                }
            }
            None if ours.as_ref() != answer.as_ref() => {
                differ.push(format!("{spelt}\n  genuine {answer:?}\n  ours    {ours:?}"));
            }
            None => {}
        }
    }
    let pinned_all: usize = DELIBERATE.iter().map(|(_, cases)| cases.len()).sum();
    assert_eq!(
        pinned_seen, pinned_all,
        "every pinned case is in the corpus"
    );
    assert!(
        differ.is_empty(),
        "{} of {} cases differ from Debugger 2.08:\n{}",
        differ.len(),
        recorded.len(),
        differ
            .iter()
            .take(300)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Where the emulator lists a word otherwise than Debugger 2.08, each a
/// fault of Debugger 2.08's, and the emulator's line for each.
const DELIBERATE: &[(&str, &[(&str, &str)])] = &[
    (
        "Debugger 2.08 writes a narrowing shift's doubleword destination as a \
         quadword and its quadword source as a doubleword",
        &[
            ("a32 F2DA9834", "VSHRN.I32 D25,Q10,#6       ; <asimd>"),
            ("a32 F2AE9814", "VSHRN.I64 D9,Q2,#18        ; <asimd>"),
            ("a32 F2F77834", "VSHRN.I64 D23,Q10,#9       ; <asimd>"),
            ("a32 F2880812", "VSHRN.I16 D0,Q1,#8         ; <asimd>"),
            ("a32 F2FA183E", "VSHRN.I64 D17,Q15,#6       ; <asimd>"),
            ("a32 F2F9A814", "VSHRN.I64 D26,Q2,#7        ; <asimd>"),
            ("a32 F29C7830", "VSHRN.I32 D7,Q8,#4         ; <asimd>"),
            ("a32 F2D35830", "VSHRN.I32 D21,Q8,#13       ; <asimd>"),
            ("a32 F2AA9814", "VSHRN.I64 D9,Q2,#22        ; <asimd>"),
        ],
    ),
    (
        "Debugger 2.08 lists a doubleword transfer with P clear and W set, which \
         the processor takes as undefined, as post-indexed",
        &[
            ("a32 E0A640D6", "<undefined>"),
            ("a32 B02360D2", "<undefined>"),
            ("a32 E0E62EFA", "<undefined>"),
            ("a32 E02D60F8", "<undefined>"),
        ],
    ),
    (
        "Debugger 2.08 lists a fused multiply of quadwords naming an odd \
         doubleword, which is undefined",
        &[
            ("a32 F245BC57", "<undefined>"),
            ("a32 F20B9CF9", "<undefined>"),
            ("a32 F24DECFD", "<undefined>"),
            ("a32 F26C4CDF", "<undefined>"),
            ("a32 F2643CD1", "<undefined>"),
        ],
    ),
    (
        "Debugger 2.08 lists a fixed-point conversion with more fraction bits \
         than its size, which is no VFP instruction, with a negative count",
        &[
            ("a32 1EBEDA4E", "CDPNE   CP10,11,C13,C14,C14,2"),
            ("a32 BEFF9A6B", "CDPLT   CP10,15,C9,C15,C11,3"),
        ],
    ),
];
