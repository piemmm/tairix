//! What BASIC keeps of a program's text to run it faster — what each name in
//! it names, and which line a routine's body is on, sought only once
//! something asks — is never what a program sees otherwise: a name is looked
//! up again wherever its text, or what it could name, has changed, and every
//! line asked for is the one the text is on.

mod common;

use std::fmt::Write;

use common::{basic, command, hosted, kernel, run_in, run_program, Screen};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{DISC, SLOT_BYTES};

/// `P%` left at the first place from `PAGE` on that holds `bytes`.
fn sought(bytes: &[u8]) -> String {
    let same: Vec<String> = (0..)
        .zip(bytes)
        .map(|(n, b)| format!("P%?{n}={b}"))
        .collect();
    format!("P%=PAGE:REPEAT P%+=1:UNTIL {}", same.join(" AND "))
}

/// `PRINT`'s, `DEF`'s and `PROC`'s tokens.
const PRINT: u8 = 0xF1;
const DEF: u8 = 0xDD;
const PROC: u8 = 0xF2;

#[test]
fn a_name_whose_text_changed_names_what_it_now_says() {
    let find = sought(&[PRINT, b'q', b'a']);
    let said = basic(&format!(
        "qa=1:qb=2:{find}\nFOR I%=1 TO 3\nPRINTqa\nP%?2=ASC\"b\"\nNEXT\n"
    ));
    assert_eq!(said, "         1\n         2\n         2\n");
}

/// The byte after a name decides what it names: `q` the variable, `q(` the
/// array.
#[test]
fn a_name_is_another_once_a_bracket_follows_it() {
    let find = sought(&[PRINT, b'q', b' ', b'1', b')']);
    let said = basic(&format!(
        "DIM q(1):q=5:q(1)=9:{find}\nON ERROR PRINT:P%?2=ASC\"(\"\nPRINTq 1)\nEND\n"
    ));
    assert_eq!(said, "         5         1\n         9\n");
}

#[test]
fn text_evaluated_where_other_text_was_names_what_it_says() {
    let said = basic(
        "qa=1:qb=2:q%=3\nFOR I%=0 TO 2:PRINT EVAL(MID$(\"qaqbq%\",1+2*I%,2));:NEXT:PRINT\n\
         PRINT EVAL(\"FNa\");EVAL(\"FNb\");EVAL(\"FNa\")\nEND\nDEF FNa=7\nDEF FNb=8\n",
    );
    assert_eq!(said, "         1         2         3\n         787\n");
}

#[test]
fn clear_forgets_what_each_name_named() {
    let said = basic("ON ERROR PRINT;ERR:END\nq=5\nPRINT q\nCLEAR\nGOTO 30\n");
    assert_eq!(said, "         5\n26\n", "no such variable any more");
    // The variables made after it in another order, so where each was is
    // another's.
    let said = basic(
        "q=1:r=2:s$=\"s\"\nREPEAT PRINT q;r;s$:N%+=1\n\
         IF N%=1 THEN CLEAR:s$=\"t\":r=4:q=3:GOTO 20\n",
    );
    assert_eq!(said, "         12s\n         34t\n");
}

#[test]
fn a_program_run_again_starts_with_no_names() {
    let said = basic(
        "ON ERROR PRINT;ERR:END\nIF A%>0 THEN PRINT q\nq=5:A%+=1:IF A%=1 THEN GOTO 20\nRUN\n",
    );
    assert_eq!(said, "         5\n26\n");
}

/// The same program at the same address under a BASIC started anew, which
/// `*FX 1` tells it is.
#[test]
fn a_basic_started_anew_knows_none_of_the_names_the_last_one_did() {
    let said = basic(
        "ON ERROR PRINT;ERR:END\nSYS \"OS_Byte\",1,0,255 TO ,N%:IF N%=0 THEN q=5\nPRINT q\n\
         SYS \"OS_GetEnv\" TO E$\n*FX 1,1\nOSCLI E$\n",
    );
    assert_eq!(said, "         5\n26\n");
}

/// So with one started from another's prompt, where the line typed is where
/// the last one's was.
#[test]
fn a_basic_started_from_a_prompt_knows_none_of_the_last_one_s_names() {
    let mut kernel = kernel(SLOT_BYTES, b"qz=5\rPRINT qz\r*BASIC\rPRINT qz\rQUIT\r");
    let entered = command(&mut kernel.os(), "BASIC");
    assert!(entered.is_err(), "BASIC entered as the application");
    kernel.run(1 << 28);
    let screen = kernel
        .os()
        .extension::<Screen>()
        .map(|s| String::from_utf8_lossy(&s.0).replace("\n\r", "\n"))
        .unwrap_or_default();
    let said: Vec<&str> = screen
        .split("PRINT qz\n")
        .skip(1)
        .filter_map(|after| after.lines().find(|line| !line.is_empty()))
        .collect();
    assert_eq!(said, ["         5", "Unknown or missing variable"]);
}

#[test]
fn a_routine_is_the_one_its_text_and_the_program_name_now() {
    // The call changed to another's name, both routines known already.
    let call = sought(&[PROC, b'q', b'a', b':', b'R']);
    let said = basic(&format!(
        "PROCqb:{call}\nFOR I%=1 TO 2\nPROCqa:R%=0\nP%?2=ASC\"b\"\nNEXT\nEND\n\
         DEF PROCqa:PRINT \"a\":ENDPROC\nDEF PROCqb:PRINT \"b\":ENDPROC\n"
    ));
    assert_eq!(said, "b\na\nb\n");
    // The definition renamed: the call finds it until the variables go.
    let definition = sought(&[DEF, PROC, b'q', b'a']);
    let said = basic(&format!(
        "ON ERROR PRINT;ERR:END\n{definition}\nPROCqa\nP%?3=ASC\"c\"\nPROCqa\nCLEAR\nPROCqa\nEND\n\
         DEFPROCqa:PRINT \"a\":ENDPROC\n"
    ));
    assert_eq!(said, "a\na\n29\n");
}

/// One place in the text names the array of whichever call is running.
#[test]
fn a_local_array_is_its_own_call_s() {
    let said = basic(
        "DIM a%(1):a%(1)=7\nPROCb(1):PRINT a%(1)\nEND\nDEF PROCb(N%)\nLOCAL a%()\n\
         DIM a%(N%):a%(1)=N%*10:a%(N%)+=1\nIF N%<3 THEN PROCb(N%+1)\nPRINT a%(1);a%(N%)\nENDPROC\n",
    );
    assert_eq!(said, "        301\n        201\n        1111\n         7\n");
}

/// More names than are remembered, met again and again.
#[test]
fn names_past_those_remembered_are_still_each_their_own() {
    let mut program = String::from("total=0:FOR I%=1 TO 3\n");
    for n in 0..1500 {
        let _ = writeln!(program, "v{n}=I%*{n}:total+=v{n}-{n}");
    }
    program.push_str("NEXT:PRINT total\n");
    let expected = (0..1500).sum::<u32>() * 3;
    assert_eq!(basic(&program), format!("{expected:>10}\n"));
}

/// What `body`, after `DEF PROCa:` on line 40, prints of an error: its
/// number and the line it is told to be on.
fn on_the_def_line(body: &str) -> String {
    basic(&format!(
        "ON ERROR PRINT;ERR;\" \";ERL:END\nPROCa:PRINT 1/0\nEND\nDEF PROCa:{body}\nDATA 5\nDATA 6\n\
         DEF PROCb:ENDPROC\nDEF FNbig=1E12\nDEF FNone=1\n"
    ))
}

#[test]
fn an_error_on_a_routine_s_first_line_is_on_that_line() {
    for body in [
        "PRINT 1/0",
        // Entered and left another first.
        "PROCb:PRINT 1/0",
        "X=FNone+1/0",
        "PRINT EVAL(\"1/0\")",
        // Evaluated text that calls a routine.
        "PRINT EVAL(\"FNone/0\")",
        "LOCAL X%,Y%:PRINT 1/0:ENDPROC",
        "IF TRUE THEN PRINT 1/0",
        "REPEAT PRINT 1/0:UNTIL TRUE",
    ] {
        assert_eq!(on_the_def_line(body), "18 40\n", "{body}");
    }
    // Met where the line ends, its last function returned from.
    assert_eq!(on_the_def_line("A%=FNbig"), "20 40\n");
    // The caller's line taken up again.
    assert_eq!(on_the_def_line("PROCb:ENDPROC"), "18 20\n");
}

#[test]
fn erl_and_a_handler_on_a_routine_s_first_line_are_that_line_s() {
    let said = basic(
        "ON ERROR ON ERROR OFF:PROCa\nERROR 1,\"first\"\nEND\n\
         DEF PROCa:PRINT ERL:ERROR 2,\"second\"\n",
    );
    assert_eq!(said, "        20\nsecond at line 40\n");
    let said = basic(
        "PROCa\nEND\nREM\n\
         DEF PROCa:LOCAL ERROR:ON ERROR LOCAL ON ERROR OFF:ERROR 3,\"again\"\nPRINT 1/0\n",
    );
    assert_eq!(said, "again at line 40\n");
}

#[test]
fn restore_from_a_routine_s_first_line_counts_from_it() {
    let said = on_the_def_line("RESTORE +1:READ X%:PRINT X%:RESTORE +2:READ X%:PRINT X%:END");
    assert_eq!(said, "         5\n         6\n");
}

/// The assembler lists the statement it is on, wherever that is.
#[test]
fn assembler_on_a_routine_s_first_line_is_listed_as_on_any_other() {
    let code = "P%=C%:[OPT 1:MOV R0,R0:MOV R1,#1:]";
    // Without its first column, an address the program's length moves.
    let listed = |before: &str, after: &str| -> Vec<String> {
        basic(&format!("DIM C% 16\n{before}\nEND\n{after}\n"))
            .lines()
            .map(|line| line.get(8..).unwrap_or_default().to_string())
            .collect()
    };
    let here = listed(code, "REM");
    assert!(
        here.iter().any(|line| line.ends_with("MOV R0,R0")),
        "{here:?}"
    );
    assert_eq!(listed("PROCa", &format!("DEF PROCa:{code}:ENDPROC")), here);
}

#[test]
fn a_trace_shows_the_lines_a_routine_begins_after_its_first() {
    let said =
        basic("TRACE ON\nPROCa\nTRACE OFF:END\nDEF PROCa:PRINT \"a\"\nPRINT \"b\"\nENDPROC\n");
    assert_eq!(said, "[20] a\n[50] b\n[60] [30] ");
}

/// A library's routine is on its library's line, and the library is named,
/// as recorded.
#[test]
fn an_error_in_a_library_s_routine_is_on_the_library_s_line() {
    let library = common::saved(&[
        "REM> lib",
        "DEF PROCl:PRINT 1/0",
        "DEF PROCm:PRINT EVAL(\"1/0\")",
    ]);
    let disc = Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Lib,ffb"), &library);
    let said = |call: &str| {
        let program =
            format!("LIBRARY \"HostFS:$.Lib\"\nON ERROR PRINT;ERL;MID$(REPORT$,17):END\n{call}\n");
        run_in(hosted(SLOT_BYTES, &disc), "BASIC", program, 1 << 32).text()
    };
    assert_eq!(said("PROCl"), "20 in \"lib\"\n");
    assert_eq!(said("PROCm"), "30 in \"lib\"\n");
    assert_eq!(said("PRINT 1/0"), "30\n", "the program's own has no name");
}

/// A return goes on past the end of a line held nowhere: text a program
/// wrote into its own memory for a routine it made.
#[test]
fn a_routine_whose_body_is_in_no_text_runs_on_from_line_to_line() {
    // PROCa's entry, the first on its chain at &8500, has its body moved to
    // lines laid in `T%`: the first asks its number, by evaluating a string.
    let said = run_program(
        "BASIC",
        "DIM T% 63,L% 15:PROCa\n\
         A$=CHR$13+CHR$0+CHR$1+CHR$22+CHR$&F1+\"EVAL(\"+CHR$34+\"5\"+CHR$34+\")\"\n\
         $L%=\"\":A$=CHR$&F1+CHR$&A0+\"(\"+CHR$34+\"5\"+CHR$34+\"):\"+CHR$&F1+\";\"+CHR$&9F\n\
         B$=CHR$&F1+CHR$34+\"next\"+CHR$34+\":\"+CHR$&E1\n\
         T%?0=13:T%?1=0:T%?2=1:T%?3=4+LENA$:$(T%+4)=A$\n\
         U%=T%+4+LENA$:U%?0=13:U%?1=0:U%?2=2:U%?3=4+LENB$:$(U%+4)=B$\n\
         E%=!&8500:!(E%+8+4)=T%+4:PROCa:PRINT \"back\"\nEND\nDEF PROCa:ENDPROC\n",
        &[],
    );
    assert_eq!(said.text(), "         5\n0\nnext\nback\n");
}
