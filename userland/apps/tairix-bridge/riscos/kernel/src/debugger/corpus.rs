//! The disassembly corpus (`plans/RISCOS-EMULATOR.md` §15.4): A32 words and
//! Thumb halfwords, each at an address, and what Debugger 2.08 wrote for
//! each, shared by the replay and the reference harness that records it.
//!
//! A case is `a32 WORD` or `t16 HALFWORD` in hexadecimal, then `@ADDRESS`
//! where it is not `&8000`. The probe program writes each text's bytes in
//! hexadecimal on a line numbered as its case, or `E` and the error's
//! number. The answers give each case, then `= ` and its text with every
//! remark or phrase a calibration case shows to be of a kind written as
//! `<kind>`, so neither RISC OS's words nor the emulator's are compared; the
//! rest is written as it was, `\xHH` for a byte outside printable ASCII and
//! `\\` for a backslash.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use tairix_riscos_arm::instruction::listing::{Kind, Need, Phrase, Register, Warning};

use crate::corpus::{answers_head, hex_bytes};

/// The address a case without one is disassembled at.
pub const DEFAULT_AT: u32 = 0x8000;

/// Which disassembler a case is given to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Set {
    /// `Debugger_Disassemble`.
    A32,
    /// `Debugger_DisassembleThumb`.
    Thumb,
}

impl Set {
    const fn name(self) -> &'static str {
        match self {
            Self::A32 => "a32",
            Self::Thumb => "t16",
        }
    }

    const fn digits(self) -> usize {
        match self {
            Self::A32 => 8,
            Self::Thumb => 4,
        }
    }

    const fn swi(self) -> &'static str {
        match self {
            Self::A32 => "XDebugger_Disassemble",
            Self::Thumb => "XDebugger_DisassembleThumb",
        }
    }
}

/// A case of the corpus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Case {
    /// The disassembler.
    pub set: Set,
    /// The word, or the halfword in the low half.
    pub word: u32,
    /// The address it is disassembled at.
    pub at: u32,
}

impl Case {
    /// The case as the corpus and the answers spell it.
    #[must_use]
    pub fn spelt(&self) -> String {
        let mut spelt = format!(
            "{} {:0width$X}",
            self.set.name(),
            self.word,
            width = self.set.digits()
        );
        if self.at != DEFAULT_AT {
            let _ = write!(spelt, " @{:08X}", self.at);
        }
        spelt
    }
}

/// The case `spelt` spells.
fn case_of(spelt: &str) -> Option<Case> {
    let mut words = spelt.split(' ');
    let set = match words.next()? {
        "a32" => Set::A32,
        "t16" => Set::Thumb,
        _ => return None,
    };
    let word = words.next()?;
    if word.len() != set.digits() {
        return None;
    }
    let word = u32::from_str_radix(word, 16).ok()?;
    let at = match words.next() {
        None => DEFAULT_AT,
        Some(at) => {
            let at = at.strip_prefix('@').filter(|at| at.len() == 8)?;
            u32::from_str_radix(at, 16).ok()?
        }
    };
    words.next().is_none().then_some(Case { set, word, at })
}

/// The cases `corpus` holds.
///
/// # Errors
///
/// The line of the corpus that is not a case.
pub fn cases(corpus: &str) -> Result<Vec<Case>, String> {
    corpus
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .map(|(index, l)| case_of(l).ok_or_else(|| format!("line {}: not a case", index + 1)))
        .collect()
}

/// Each remark's and phrase's kind, and the case whose text shows it: a
/// remark's case shows it last, a phrase's is it whole.
pub const CALIBRATION: [(Kind, Case); 45] = [
    (Kind::Phrase(Phrase::Undefined), a32(0xE7F4_4EF5)),
    (Kind::Phrase(Phrase::Unpredictable), thumb(0x4400)),
    (Kind::Needs(Need::V5), a32(0xE12F_FF30)),
    (Kind::Needs(Need::V5te), a32(0xE100_3281)),
    (Kind::Needs(Need::V6), a32(0xE6BF_0F31)),
    (Kind::Needs(Need::V6k), a32(0xE1D1_0F9F)),
    (Kind::Needs(Need::V6t2), a32(0xE060_3291)),
    (Kind::Needs(Need::V7), a32(0xF57F_F05F)),
    (Kind::Needs(Need::V7mp), a32(0xF519_F1B6)),
    (Kind::Needs(Need::V7ve), a32(0xE140_0071)),
    (Kind::Needs(Need::V8), a32(0xE10D_0042)),
    (Kind::Needs(Need::V8_4), a32(0xF57F_F044)),
    (Kind::Needs(Need::Vfp), a32(0xEE31_0B02)),
    (Kind::Needs(Need::Vfp3), a32(0xEEB7_0B00)),
    (Kind::Needs(Need::Vfp3Half), a32(0xEEF2_9A6F)),
    (Kind::Needs(Need::Vfp4), a32(0xEEED_EAA5)),
    (Kind::Needs(Need::Asimd), a32(0xF280_0001)),
    (Kind::Needs(Need::AsimdFp), a32(0xF2A9_91E5)),
    (Kind::Needs(Need::Asimd2Fp), a32(0xF206_1C32)),
    (Kind::Needs(Need::AsimdHalf), a32(0xF3B6_0600)),
    (Kind::Needs(Need::V8_1), a32(0xF110_0000)),
    (Kind::Needs(Need::VfpOrAsimd), a32(0xED10_0B00)),
    (Kind::Register(Register::Id), a32(0xEE00_0F10)),
    (Kind::Register(Register::Control), a32(0xEE01_0F10)),
    (
        Kind::Register(Register::TranslationTableBase),
        a32(0xEE02_0F10),
    ),
    (
        Kind::Register(Register::DomainAccessControl),
        a32(0xEE03_0F10),
    ),
    (Kind::Register(Register::FaultStatus), a32(0xEE05_0F10)),
    (Kind::Register(Register::FaultAddress), a32(0xEE06_0F10)),
    (Kind::Register(Register::CacheOperations), a32(0x4E27_2FB9)),
    (Kind::Register(Register::TlbOperations), a32(0xEE08_0F10)),
    (Kind::Warning(Warning::Unpredictable), a32(0xEAFF_BFFE)),
    (Kind::Warning(Warning::NotR15), a32(0x2104_805F)),
    (Kind::Warning(Warning::PcWriteback), a32(0x865F_060E)),
    (Kind::Warning(Warning::RdIsRn), a32(0xE18E_EF98)),
    (Kind::Warning(Warning::RdIsRm), a32(0xE1CA_7E97)),
    (Kind::Warning(Warning::RmIsRn), a32(0xE10D_509D)),
    (Kind::Warning(Warning::RdLoIsRdHi), a32(0xE09A_AA95)),
    (Kind::Warning(Warning::RdLoIsRm), a32(0xE0B2_8398)),
    (Kind::Warning(Warning::ShiftByR15), a32(0xE151_FF7F)),
    (Kind::Warning(Warning::StoresPc), a32(0xE9AB_C48A)),
    (Kind::Warning(Warning::OddPair), a32(0xE1A0_BE93)),
    (Kind::Warning(Warning::RnInList), a32(0xE975_EEFC)),
    (Kind::Warning(Warning::BytePc), a32(0xB5FE_FDA6)),
    (Kind::Warning(Warning::WritebackAndUser), a32(0xE96D_0003)),
    (Kind::Warning(Warning::BadSpecialRegister), a32(0xEEEB_6A10)),
];

const fn a32(word: u32) -> Case {
    Case {
        set: Set::A32,
        word,
        at: DEFAULT_AT,
    }
}

const fn thumb(halfword: u32) -> Case {
    Case {
        set: Set::Thumb,
        word: halfword,
        at: DEFAULT_AT,
    }
}

/// The BASIC line number the probe disassembles case `index` on.
#[must_use]
pub const fn line_number(index: usize) -> usize {
    10 * (index + 3)
}

/// The probe program, a text one, writing what each case's text is to
/// `output` a byte at a time, since a text may outgrow a BASIC string's
/// hexadecimal; a BASIC error is recorded as `!` and its number.
#[must_use]
pub fn program(cases: &[Case], output: &str) -> String {
    let end = line_number(cases.len());
    let mut text = format!(
        "10 F%=OPENOUT\"{output}\"\n20 ON ERROR BPUT#F%,STR$ERL+\" !\"+STR$ERR:IF ERL<{end} THEN GOTO ERL+10 ELSE CLOSE#F%:QUIT\n"
    );
    for (index, case) in cases.iter().enumerate() {
        let n = line_number(index);
        let _ = writeln!(
            text,
            "{n} SYS\"{}\",&{:X},&{:X} TO E%,R%,L%;V%:PROCw({n})",
            case.set.swi(),
            case.word,
            case.at
        );
    }
    let _ = writeln!(text, "{end} CLOSE#F%:QUIT");
    let _ = writeln!(
        text,
        "{} DEF PROCw(N%):LOCAL Q%:BPUT#F%,STR$N%;:IF V% AND 1 THEN BPUT#F%,\" E\"+STR$~!E% ELSE FOR Q%=0 TO L%-1:BPUT#F%,\" \"+RIGHT$(\"0\"+STR$~R%?Q%,2);:NEXT:BPUT#F%,\"\"",
        end + 10
    );
    let _ = writeln!(text, "{} ENDPROC", end + 20);
    text
}

/// What the probe wrote for a case: the text's bytes, or an error's number.
pub type Written = Result<Vec<u8>, u32>;

/// What the probe wrote for each of `count` cases.
///
/// # Errors
///
/// A case the probe wrote nothing for, wrote twice, or wrote what is
/// neither bytes nor an error.
pub fn results(written: &[u8], count: usize) -> Result<Vec<Written>, String> {
    let mut results: Vec<Option<Written>> = Vec::new();
    results.resize(count, None);
    for record in written.split(|&b| b == b'\n').filter(|r| !r.is_empty()) {
        let record = String::from_utf8_lossy(record);
        let record = record.trim_end();
        let (number, rest) = record.split_once(' ').unwrap_or((record, ""));
        let Ok(number) = number.parse::<usize>() else {
            return Err(format!("the probe wrote {record:?}"));
        };
        let index = (number / 10).checked_sub(3).filter(|_| number % 10 == 0);
        let Some(slot) = index.and_then(|i| results.get_mut(i)) else {
            return Err(format!("the probe wrote for line {number}"));
        };
        if let Some(error) = rest.strip_prefix('!') {
            return Err(format!("BASIC met error {error} at line {number}"));
        }
        let result = match rest.strip_prefix('E') {
            Some(error) => Err(u32::from_str_radix(error.trim(), 16)
                .map_err(|_| format!("line {number}'s error {error:?}"))?),
            None if rest.is_empty() => Ok(Vec::new()),
            None => Ok(hex_bytes(&rest.replace(' ', ""))
                .ok_or_else(|| format!("line {number}'s bytes {rest:?}"))?),
        };
        if slot.replace(result).is_some() {
            return Err(format!("the probe wrote twice for line {number}"));
        }
    }
    results
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            r.ok_or_else(|| format!("the probe wrote nothing for line {}", line_number(i)))
        })
        .collect()
}

/// A text's parts: the instruction, then each remark after the gap and the
/// separator that come before it.
struct Parts<'a> {
    head: &'a [u8],
    remarks: Vec<Remark<'a>>,
}

struct Remark<'a> {
    gap: &'a [u8],
    separator: &'a [u8],
    text: &'a [u8],
}

/// Whether `remark` is a constant: `="c"` or `=` and a number.
fn constant(remark: &[u8]) -> bool {
    remark.first() == Some(&b'=')
}

/// `text`'s parts. A constant's character may be a `;`, so a remark that
/// starts as a constant ends where its constant does.
fn parts(text: &[u8]) -> Parts<'_> {
    let Some(first) = text.iter().position(|&b| b == b';') else {
        return Parts {
            head: text,
            remarks: Vec::new(),
        };
    };
    let head = text[..first].trim_ascii_end();
    let mut remarks = Vec::new();
    let mut at = head.len();
    while at < text.len() {
        let gap_end = text[at..]
            .iter()
            .position(|&b| b != b' ')
            .map_or(text.len(), |n| at + n);
        let gap = &text[at..gap_end];
        if text.get(gap_end) != Some(&b';') {
            // Trailing spaces, or bytes no remark explains: kept as written.
            remarks.push(Remark {
                gap,
                separator: &[],
                text: &text[gap_end..],
            });
            break;
        }
        let start = text[gap_end + 1..]
            .iter()
            .position(|&b| b != b' ')
            .map_or(text.len(), |n| gap_end + 1 + n);
        let rest = &text[start..];
        let length = if rest.starts_with(b"=\"") && rest.len() >= 4 && rest[3] == b'"' {
            4
        } else if constant(rest) {
            rest.iter().position(|&b| b == b' ').unwrap_or(rest.len())
        } else {
            let to = rest.iter().position(|&b| b == b';').unwrap_or(rest.len());
            rest[..to].trim_ascii_end().len()
        };
        remarks.push(Remark {
            gap,
            separator: &text[gap_end..start],
            text: &rest[..length],
        });
        at = start + length;
    }
    Parts { head, remarks }
}

/// The message each calibration case's text shows, by its kind's name, from
/// what the probe wrote for [`CALIBRATION`]'s cases in order.
///
/// # Errors
///
/// A calibration case that met an error, a remark's case with no remark, a
/// phrase's with one, or two kinds shown by one message.
pub fn messages(written: &[Written]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let mut messages: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for (&(kind, case), written) in CALIBRATION.iter().zip(written) {
        let message = message(kind, case, written)?;
        if let Some((other, _)) = messages.iter().find(|(_, m)| *m == message) {
            return Err(format!(
                "calibrations {other} and {} show one message",
                kind.name()
            ));
        }
        messages.push((kind.name(), message));
    }
    Ok(messages)
}

/// The message calibration case `case` shows for `kind`: a phrase's whole
/// text, a remark's the last its text carries.
///
/// # Errors
///
/// The case met an error, or shows no message of the kind's shape.
pub fn message(kind: Kind, case: Case, written: &Written) -> Result<Vec<u8>, String> {
    let name = kind.name();
    let text = written
        .as_ref()
        .map_err(|error| format!("calibration {name} ({}) met error &{error:X}", case.spelt()))?;
    let parts = parts(text);
    match (kind, parts.remarks.last()) {
        (Kind::Phrase(_), None) => Ok(text.clone()),
        (Kind::Phrase(_), Some(_)) => Err(format!(
            "calibration {name} ({}) is no phrase",
            case.spelt()
        )),
        (_, Some(remark)) if !remark.separator.is_empty() && !constant(remark.text) => {
            Ok(remark.text.to_vec())
        }
        (_, _) => Err(format!(
            "calibration {name} ({}) shows no remark",
            case.spelt()
        )),
    }
}

/// Writes `bytes` as the answers write text.
fn escape(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7E => out.push(char::from(b)),
            _ => {
                let _ = write!(out, "\\x{b:02X}");
            }
        }
    }
}

/// `text` as the answers write it, each message of `messages` by its kind.
#[must_use]
pub fn reduce(text: &[u8], messages: &[(&str, Vec<u8>)]) -> String {
    let kind_of = |bytes: &[u8]| {
        messages
            .iter()
            .find(|(_, message)| message.as_slice() == bytes)
            .map(|(kind, _)| *kind)
    };
    let mut out = String::new();
    let parts = parts(text);
    if parts.remarks.is_empty() {
        if let Some(kind) = kind_of(text) {
            let _ = write!(out, "<{kind}>");
            return out;
        }
    }
    escape(&mut out, parts.head);
    for remark in &parts.remarks {
        escape(&mut out, remark.gap);
        escape(&mut out, remark.separator);
        match kind_of(remark.text).filter(|_| !constant(remark.text)) {
            Some(kind) => {
                let _ = write!(out, "<{kind}>");
            }
            None => escape(&mut out, remark.text),
        }
    }
    out
}

/// The answers file: `provenance`, then each case and its text.
#[must_use]
pub fn answers(
    provenance: &[String],
    cases: &[Case],
    written: &[Written],
    messages: &[(&str, Vec<u8>)],
) -> String {
    let mut out = answers_head(provenance);
    for (case, written) in cases.iter().zip(written) {
        out.push_str(&case.spelt());
        out.push('\n');
        match written {
            Ok(text) => {
                let _ = writeln!(out, "= {}", reduce(text, messages));
            }
            Err(error) => {
                let _ = writeln!(out, "! {error:X}");
            }
        }
    }
    out
}

/// A case's recorded answer: its text as the answers write it, or the
/// error's number.
pub type Answer = Result<String, u32>;

/// The answers `recorded` holds.
///
/// # Errors
///
/// The answers' line out of its place.
pub fn recorded(recorded: &str) -> Result<Vec<(Case, Answer)>, String> {
    let mut answers = Vec::new();
    let mut lines = recorded.lines().filter(|l| !l.starts_with('#'));
    while let Some(spelt) = lines.next() {
        let case = case_of(spelt).ok_or_else(|| format!("{spelt:?} is no case"))?;
        let line = lines.next().ok_or("a case without its answer")?;
        let answer = if let Some(text) = line.strip_prefix("= ") {
            Ok(text.to_string())
        } else {
            let error = line
                .strip_prefix("! ")
                .ok_or_else(|| format!("{line:?} is no answer"))?;
            Err(u32::from_str_radix(error, 16).map_err(|_| format!("{line:?} is no error"))?)
        };
        answers.push((case, answer));
    }
    Ok(answers)
}

#[cfg(test)]
#[path = "corpus_tests.rs"]
mod tests;
