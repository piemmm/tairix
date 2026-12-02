//! The reference harness's part for Debugger 2.08's disassembly: the
//! calibration cases, then each case in [`CASES`], disassembled by genuine
//! RISC OS 5's Debugger, and what each wrote recorded to [`ANSWERS`], which
//! `tairix-riscos-kernel`'s replay holds the module to. Each remark and
//! phrase is recorded by the kind its calibration case shows it to be.
//!
//! The cases run in programs of [`CHUNK`] cases, each built by the corpus's
//! own probe program and writing what its cases' texts are to a file of its
//! own.

use std::path::Path;

use tairix_riscos_kernel::debugger::corpus::{self, Case, Written, CALIBRATION};

use super::find;

/// The cases, from the workspace's root.
pub(super) const CASES: &str =
    "userland/apps/tairix-bridge/riscos/kernel/tests/riscos5/disassembly.txt";
/// The answers the harness records.
pub(super) const ANSWERS: &str =
    "userland/apps/tairix-bridge/riscos/kernel/tests/riscos5/disassembled.txt";

/// The most cases one program disassembles: a quarter of the largest
/// program a probe has had BASIC V load.
const CHUNK: usize = 1000;

/// The HostFS name of chunk `n`'s program.
fn program_name(n: usize) -> String {
    format!("Dis{n}")
}

/// The HostFS name chunk `n` writes its texts to.
fn written_name(n: usize) -> String {
    format!("Disd{n}")
}

/// The cases `text` holds.
pub(super) fn cases(text: &str) -> Result<Vec<Case>, String> {
    corpus::cases(text).map_err(|e| format!("riscos: {CASES}: {e}"))
}

/// Every case a run disassembles: the calibration's, then the corpus's.
fn run_cases(cases: &[Case]) -> Vec<Case> {
    CALIBRATION
        .iter()
        .map(|(_, case)| *case)
        .chain(cases.iter().copied())
        .collect()
}

/// The chunks a run disassembles.
fn chunks(cases: &[Case]) -> usize {
    (CALIBRATION.len() + cases.len()).div_ceil(CHUNK)
}

/// The programs the harness stages, chunk by chunk.
pub(super) fn staged(cases: &[Case]) -> Vec<(String, Vec<u8>)> {
    run_cases(cases)
        .chunks(CHUNK)
        .enumerate()
        .map(|(n, chunk)| {
            let output = format!("HostFS:$.{}", written_name(n));
            (
                program_name(n),
                corpus::program(chunk, &output).into_bytes(),
            )
        })
        .collect()
}

/// The `!Boot` commands that run every chunk.
pub(super) fn run(cases: &[Case]) -> Vec<String> {
    (0..chunks(cases))
        .map(|n| format!("BASIC -quit HostFS:$.{}", program_name(n)))
        .collect()
}

/// Each HostFS file a run leaves.
pub(super) fn left(cases: &[Case]) -> Vec<String> {
    (0..chunks(cases))
        .flat_map(|n| [program_name(n), written_name(n)])
        .collect()
}

/// The answers file: the recording's provenance, then each case and its
/// text, from the files the chunks left in `hostfs`.
pub(super) fn answers(
    provenance: &[String],
    cases: &[Case],
    hostfs: &Path,
) -> Result<String, String> {
    let all = run_cases(cases);
    let mut written: Vec<Written> = Vec::with_capacity(all.len());
    for (n, chunk) in all.chunks(CHUNK).enumerate() {
        let name = written_name(n);
        let path = find(hostfs, &name).ok_or_else(|| format!("riscos: BASIC left no {name}"))?;
        let bytes = std::fs::read(&path).map_err(|e| format!("riscos: {}: {e}", path.display()))?;
        written.extend(
            corpus::results(&bytes, chunk.len()).map_err(|e| format!("riscos: {name}: {e}"))?,
        );
    }
    let (calibration, texts) = written.split_at(CALIBRATION.len());
    let messages = corpus::messages(calibration).map_err(|e| format!("riscos: {e}"))?;
    Ok(corpus::answers(provenance, cases, texts, &messages))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use tairix_riscos_arm::instruction::listing::Kind;

    use super::*;

    fn corpus(count: usize) -> Vec<Case> {
        let text = (0..count).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "a32 {:08X}", 0xE3A0_0000 + n);
            text
        });
        cases(&text).expect("cases")
    }

    #[test]
    fn the_calibration_runs_first_and_every_chunk_is_staged_run_and_left() {
        let cases = corpus(CHUNK);
        let staged = staged(&cases);
        assert_eq!(staged.len(), 2);
        assert_eq!(staged[1].0, "Dis1");
        let first = String::from_utf8_lossy(&staged[0].1).into_owned();
        assert!(first.starts_with("10 F%=OPENOUT\"HostFS:$.Disd0\""));
        let calibration = CALIBRATION[0].1;
        assert!(first.contains(&format!("&{:X},&8000", calibration.word)));
        assert_eq!(
            run(&cases),
            ["BASIC -quit HostFS:$.Dis0", "BASIC -quit HostFS:$.Dis1"]
        );
        assert_eq!(left(&cases), ["Dis0", "Disd0", "Dis1", "Disd1"]);
    }

    #[test]
    fn the_answers_tell_remarks_by_kind_and_join_the_chunks_in_order() {
        let scratch =
            tairix_fuzzseed::scratch::Scratch::under(&std::env::temp_dir(), "riscos-disassembly");
        let cases = corpus(CHUNK);
        let line = |index: usize, text: &str| {
            let hex: Vec<String> = text.bytes().map(|b| format!("{b:02X}")).collect();
            format!("{} {}\n", corpus::line_number(index), hex.join(" "))
        };
        let mut first = String::new();
        for (index, (kind, _)) in CALIBRATION.iter().enumerate() {
            first.push_str(&line(
                index,
                &match kind {
                    Kind::Phrase(_) => format!("Phrase {index}"),
                    _ => format!("X       R0  ; Remark {index}"),
                },
            ));
        }
        let in_first = CHUNK - CALIBRATION.len();
        for index in CALIBRATION.len()..CHUNK {
            first.push_str(&line(index, "MOV     R0,#1  ; Remark 2"));
        }
        std::fs::write(scratch.path().join("Disd0,ffd"), &first).expect("write");
        let mut second = String::new();
        for index in 0..CALIBRATION.len() {
            second.push_str(&line(index, "Phrase 0"));
        }
        std::fs::write(scratch.path().join("Disd1,ffd"), &second).expect("write");
        let text = answers(&["recorded".into()], &cases, scratch.path()).expect("answers");
        let back = corpus::recorded(&text).expect("recorded");
        assert_eq!(back.len(), CHUNK);
        assert_eq!(back[0].1.as_deref(), Ok("MOV     R0,#1  ; <v5>"));
        assert_eq!(back[in_first].1.as_deref(), Ok("<undefined>"));
        std::fs::remove_file(scratch.path().join("Disd1,ffd")).expect("remove");
        assert!(answers(&["recorded".into()], &cases, scratch.path()).is_err());
    }
}
