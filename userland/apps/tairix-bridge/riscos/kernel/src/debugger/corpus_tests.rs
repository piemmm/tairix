use alloc::vec;

use super::*;

#[test]
fn cases_are_read_and_spelt_back() {
    let text = "# comment\na32 E1A00001\nt16 2001 @00000000\n";
    let cases = cases(text).expect("cases");
    assert_eq!(
        cases,
        [
            Case {
                set: Set::A32,
                word: 0xE1A0_0001,
                at: DEFAULT_AT
            },
            Case {
                set: Set::Thumb,
                word: 0x2001,
                at: 0
            }
        ]
    );
    assert_eq!(cases[0].spelt(), "a32 E1A00001");
    assert_eq!(cases[1].spelt(), "t16 2001 @00000000");
}

#[test]
fn a_malformed_case_is_refused_with_its_line() {
    for bad in [
        "a32 E1A0001",
        "t16 02001",
        "x32 E1A00001",
        "a32 E1A00001 @8000",
        "a32 E1A00001 @00008000 x",
    ] {
        let text = format!("a32 E1A00001\n{bad}\n");
        assert_eq!(
            cases(&text),
            Err(String::from("line 2: not a case")),
            "{bad}"
        );
    }
}

#[test]
fn the_probe_disassembles_each_case_on_its_own_line() {
    let program = program(
        &[
            Case {
                set: Set::A32,
                word: 0xE1A0_0001,
                at: DEFAULT_AT,
            },
            Case {
                set: Set::Thumb,
                word: 0x2001,
                at: 0,
            },
        ],
        "HostFS:$.Dis0",
    );
    let lines: Vec<&str> = program.lines().collect();
    assert_eq!(lines[0], "10 F%=OPENOUT\"HostFS:$.Dis0\"");
    assert_eq!(
        lines[2],
        "30 SYS\"XDebugger_Disassemble\",&E1A00001,&8000 TO E%,R%,L%;V%:PROCw(30)"
    );
    assert_eq!(
        lines[3],
        "40 SYS\"XDebugger_DisassembleThumb\",&2001,&0 TO E%,R%,L%;V%:PROCw(40)"
    );
    assert_eq!(lines[4], "50 CLOSE#F%:QUIT");
    assert!(lines[5].starts_with("60 DEF PROCw(N%)"));
}

#[test]
fn results_read_bytes_and_errors_and_refuse_gaps() {
    let written = b"30 4D 4F 56\n40 E1E6\n";
    assert_eq!(
        results(written, 2),
        Ok(vec![Ok(b"MOV".to_vec()), Err(0x1E6)])
    );
    assert!(results(b"30 4D\n", 2).is_err());
    assert!(results(b"30 4D\n30 4D\n", 1).is_err());
    assert!(results(b"35 4D\n", 1).is_err());
    assert!(results(b"30 4G\n", 1).is_err());
    assert_eq!(
        results(b"30 !19\n", 1),
        Err(String::from("BASIC met error 19 at line 30"))
    );
}

fn messages_of(pairs: &[(&'static str, &str)]) -> Vec<(&'static str, Vec<u8>)> {
    pairs
        .iter()
        .map(|(kind, message)| (*kind, message.as_bytes().to_vec()))
        .collect()
}

#[test]
fn remarks_and_phrases_are_written_by_kind() {
    let messages = messages_of(&[
        ("undefined", "Odd thing"),
        ("v5", "Five up"),
        ("!r15", "*** No PC"),
    ]);
    assert_eq!(reduce(b"Odd thing", &messages), "<undefined>");
    assert_eq!(
        reduce(b"CLZ     R0,R1              ; Five up", &messages),
        "CLZ     R0,R1              ; <v5>"
    );
    assert_eq!(
        reduce(
            b"QADD    R0,PC,R1           ; Five up ; *** No PC",
            &messages
        ),
        "QADD    R0,PC,R1           ; <v5> ; <!r15>"
    );
    assert_eq!(reduce(b"MOV     R0,R1", &messages), "MOV     R0,R1");
}

#[test]
fn constants_are_kept_even_when_they_spell_a_separator() {
    let messages = messages_of(&[("v5", "Five up")]);
    assert_eq!(
        reduce(b"CMP     R0,#&3B            ; =\";\"", &messages),
        "CMP     R0,#&3B            ; =\";\""
    );
    assert_eq!(
        reduce(b"MOV     R0,#&FF            ; =\"\xFF\"", &messages),
        "MOV     R0,#&FF            ; =\"\\xFF\""
    );
    assert_eq!(
        reduce(b"MOV     R0,#&0100          ; =256", &messages),
        "MOV     R0,#&0100          ; =256"
    );
}

#[test]
fn an_unknown_remark_is_kept_and_a_backslash_escaped() {
    let messages = messages_of(&[("v5", "Five up")]);
    assert_eq!(
        reduce(b"X       R0  ; something\\", &messages),
        "X       R0  ; something\\\\"
    );
}

#[test]
fn calibration_takes_a_remark_s_last_and_a_phrase_s_whole_text() {
    let mut written: Vec<Written> = CALIBRATION
        .iter()
        .enumerate()
        .map(|(n, (kind, _))| {
            Ok(match kind {
                Kind::Phrase(_) => format!("Phrase {n}").into_bytes(),
                _ => format!("X       R0        ; First ; Remark {n}").into_bytes(),
            })
        })
        .collect();
    let messages = messages(&written).expect("messages");
    assert_eq!(messages.len(), CALIBRATION.len());
    assert_eq!(messages[0], ("undefined", b"Phrase 0".to_vec()));
    assert_eq!(messages[2], ("v5", b"Remark 2".to_vec()));
    written[1] = Ok(b"X       R0  ; Remark 1".to_vec());
    assert!(messages_err(&written).contains("is no phrase"));
    written[1] = Ok(b"Phrase 1".to_vec());
    written[3] = Ok(b"X       R0".to_vec());
    assert!(messages_err(&written).contains("shows no remark"));
    written[3] = Ok(b"X ; Remark 2".to_vec());
    assert!(messages_err(&written).contains("show one message"));
    written[0] = Err(0x1E6);
    assert!(messages_err(&written).contains("met error"));
}

fn messages_err(written: &[Written]) -> String {
    match messages(written) {
        Err(why) => why,
        Ok(_) => String::from("accepted"),
    }
}

#[test]
fn every_calibration_kind_is_calibrated_once_and_named_short_and_apart() {
    for (n, (kind, _)) in CALIBRATION.iter().enumerate() {
        assert!(
            CALIBRATION[n + 1..]
                .iter()
                .all(|(other, _)| other != kind && other.name() != kind.name()),
            "{kind:?}"
        );
        assert!(
            kind.name().len() <= 11,
            "{} could be a ROM's run",
            kind.name()
        );
    }
}

#[test]
fn the_answers_are_read_back() {
    let case = Case {
        set: Set::A32,
        word: 0xE1A0_0001,
        at: DEFAULT_AT,
    };
    let text = answers(
        &[String::from("recorded")],
        &[case, case],
        &[Ok(b"MOV     R0,R1".to_vec()), Err(0x1E6)],
        &[],
    );
    assert_eq!(
        recorded(&text),
        Ok(vec![
            (case, Ok(String::from("MOV     R0,R1"))),
            (case, Err(0x1E6))
        ])
    );
    assert!(recorded("a32 E1A00001\n").is_err());
    assert!(recorded("a32 E1A00001\n? x\n").is_err());
}
