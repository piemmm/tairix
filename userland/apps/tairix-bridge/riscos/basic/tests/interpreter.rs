//! The interpreter run on programs: statements, expressions, routines and
//! the machine's resumption, held to what BASIC V gives.

mod common;

use common::{basic, hosted, run_in, run_program};
use tairix_fscopy::fixture::Tree;
use tairix_riscos_filing::session::{DISC, SLOT_BYTES};
use tairix_riscos_kernel::os::{Ended, Outcome};

#[test]
fn a_program_prints_the_value_of_an_expression() {
    assert_eq!(basic("PRINT 1+2\n"), "         3\n");
}

#[test]
fn variables_hold_integers_reals_and_strings() {
    let out = basic("A%=7:b=2.5:c$=\"hi\"\nPRINT A%;b;c$\nPRINT A%*b\n");
    assert_eq!(
        out, "         72.5hi\n      17.5\n",
        "the first number is padded"
    );
}

#[test]
fn loops_count_and_end_where_they_should() {
    let out = basic(
        "FOR I%=1 TO 3:PRINT I%;:NEXT\nPRINT\nN%=0:REPEAT N%+=1:UNTIL N%=5:PRINT N%\nW%=3:WHILE W%>0:W%-=1:ENDWHILE:PRINT W%\n",
    );
    assert_eq!(
        out,
        "         1         2         3\n         5\n         0\n"
    );
}

#[test]
fn if_takes_its_then_and_else_parts_and_blocks() {
    let out = basic(
        "IF 1 THEN PRINT \"a\" ELSE PRINT \"b\"\nIF 0 THEN PRINT \"c\" ELSE PRINT \"d\"\nIF 1 THEN\nPRINT \"e\"\nELSE\nPRINT \"f\"\nENDIF\nIF 0 THEN\nPRINT \"g\"\nELSE\nPRINT \"h\"\nENDIF\n",
    );
    assert_eq!(out, "a\nd\ne\nh\n");
}

/// What BASIC V prints of `lines` as a program saved tokenised, which keeps
/// the spaces a line's end loses as text.
fn saved(lines: &[&str]) -> String {
    use tairix_openbasic::{program, tokenise, Dialect};
    let tokenised: Vec<Vec<u8>> = lines
        .iter()
        .map(|line| {
            let mut out = Vec::new();
            let start = tokenise::Start::Statement;
            tokenise::tokenise(Dialect::BasicV, line.as_bytes(), start, &mut out)
                .expect("tokenised");
            out
        })
        .collect();
    let numbered = (1..).zip(&tokenised).map(|(number, text)| program::Line {
        number: 10 * number,
        text,
    });
    let image = program::image(numbered).expect("a program");
    run_program("BASIC", image, &[]).text()
}

/// `THEN` and `OF` open a block only as a line's last byte: RISC OS 5's BASIC
/// was probed taking the lines after a `THEN` with a space after it whatever
/// the condition, and refusing an `OF` with one.
#[test]
fn a_space_after_then_or_of_opens_no_block() {
    let block = |truth: &str| {
        saved(&[
            truth,
            "IF T% THEN ",
            "PRINT \"in\"",
            "ENDIF",
            "IF T% THEN",
            "IF T% THEN ",
            "PRINT \"deep\"",
            "ENDIF",
            "PRINT \"out\"",
            "ENDIF",
        ])
    };
    assert_eq!(block("T%=TRUE"), "in\ndeep\nout\n");
    assert_eq!(block("T%=FALSE"), "in\nout\n");
    assert_eq!(
        saved(&[
            "ON ERROR PRINT ERR:END",
            "CASE 1 OF ",
            "WHEN 1:PRINT \"one\"",
            "ENDCASE",
        ]),
        "        48\n"
    );
}

#[test]
fn procedures_and_functions_take_parameters_and_restore_locals() {
    let out = basic(
        "x=1:PROCp(5):PRINT x\nPRINT FNsq(4)+1\nPRINT FNfact(5)\nEND\nDEF PROCp(x):PRINT x:ENDPROC\nDEF FNsq(n)=n*n\nDEF FNfact(n):IF n<=1 THEN =1\n=n*FNfact(n-1)\n",
    );
    assert_eq!(out, "         5\n         1\n        17\n       120\n");
}

#[test]
fn arrays_hold_elements_and_strings_slice() {
    let out = basic(
        "DIM a%(3),s$(2)\nFOR i%=0 TO 3:a%(i%)=i%*i%:NEXT\nPRINT a%(3)\ns$(1)=\"abc\":PRINT s$(1);LEN(s$(1))\nPRINT LEFT$(\"hello\",2);MID$(\"hello\",2,3);RIGHT$(\"hello\",2)\n",
    );
    assert_eq!(out, "         9\nabc3\nheelllo\n");
}

#[test]
fn data_is_read_in_order_and_restored() {
    let out = basic("READ a,b$,c\nPRINT a;b$;c\nRESTORE:READ d:PRINT d\nDATA 1,two, 3\n");
    assert_eq!(out, "         1two3\n         1\n");
}

#[test]
fn an_error_reaches_on_error_with_its_number_and_line() {
    let out = basic("ON ERROR PRINT ERR;\" \";ERL:END\nPRINT 1/0\n");
    assert_eq!(out, "        18 20\n", "a text program numbered from ten");
}

#[test]
fn error_ext_is_its_keyword_s_token_and_leaves_basic_with_its_error() {
    let run = run_program("BASIC", "ERROR EXT 99, \"Leaving\"\n", &[]);
    assert!(
        matches!(run.outcome, Outcome::Ended(Ended::Error { number: 99, .. })),
        "{:?}",
        run.outcome
    );
    let out = basic("EXTn%=7\nON ERROR PRINT ERR;REPORT$:END\nERROR EXTn%, \"plain\"\n");
    assert_eq!(
        out, "         7plain\n",
        "a name spelt from EXT is no keyword"
    );
}

#[test]
fn a_call_s_arguments_may_follow_its_name_after_spaces() {
    // Recorded on RISC OS 5.
    let out = basic(
        "PROCa (1)\nPRINT FNc (3)\nPROCa   (7)\nEND\nDEF PROCa(x):PRINT x:ENDPROC\nDEF FNc(x)=x*2\n",
    );
    assert_eq!(out, "         1\n         6\n         7\n");
}

#[test]
fn a_loop_s_end_undimensions_the_local_arrays_its_pass_dimensioned() {
    // RISC OS 5 leaves the array naming the block a later pass's end let go,
    // and refuses a third pass's DIM; each pass's end lets the block go here.
    let out = basic(concat!(
        "PROCa:END\n",
        "DEF PROCa:LOCAL a%():LOCAL ERROR:ON ERROR LOCAL PRINT \"E\";ERR:ENDPROC\n",
        "FOR i%=1 TO 3:DIM a%(i%):PRINT DIM(a%(),1);:NEXT:PRINT DIM(a%(),1):ENDPROC\n",
    ));
    assert_eq!(out, "         1         2         3E14\n");
}

#[test]
fn dim_takes_its_names_after_spaces() {
    let out = basic("DIM x% 10, a%( 3 )\nDIM  b(1)\nPRINT DIM(a%(),1)\nPRINT DIM(b(),1)\n");
    assert_eq!(out, "         3\n         1\n");
}

#[test]
fn rnd_draws_as_genuine_basic_does() {
    // Recorded on RISC OS 5 after RND(-1).
    let out =
        basic("X=RND(-1):PRINT RND(2);\" \";RND(1000);\" \";RND(&7FFFFFFF);\" \";RND(65536)\n");
    assert_eq!(out, "         2 223 278888256 14144\n");
}

#[test]
fn a_number_alone_in_a_text_program_stores_no_line() {
    let out = basic("10 A=1  \n20 PRINT A\n30\n");
    assert_eq!(out, "         1\n");
}

#[test]
fn a_program_s_own_exit_ends_basic_with_its_return_code() {
    let run = run_program(
        "BASIC",
        "PRINT 1:SYS \"OS_Exit\",0,&58454241,7:PRINT 2\n",
        &[],
    );
    assert_eq!(run.text(), "         1\n", "nothing after the exit runs");
    assert_eq!(run.outcome, Outcome::Ended(Ended::Exit { code: 7 }));
}

#[test]
fn a_program_a_command_starts_ends_basic_when_it_exits() {
    let utility = Tree::new()
        .dir(DISC)
        .file(&format!("{DISC}/Util,ffc"), &0xEF00_0011_u32.to_le_bytes());
    let run = run_in(
        hosted(SLOT_BYTES, &utility),
        "BASIC",
        "PRINT 1:*Run HostFS:$.Util\nPRINT 2\n",
        1 << 32,
    );
    assert_eq!(run.text(), "         1\n", "BASIC is not resumed");
    assert_eq!(run.outcome, Outcome::Ended(Ended::Exit { code: 0 }));
}

/// BASIC reads and writes a program's indirections in User mode, as on RISC
/// OS: memory only the privileged modes may touch aborts, and the program
/// meets the abort as an error.
#[test]
fn an_indirection_into_memory_user_mode_may_not_touch_aborts() {
    let out = basic(
        "ON ERROR PRINT ~ERR:END\n\
         SYS \"OS_DynamicArea\",0,-1,4096,-1,2,4096,0,0,\"Kept\" TO ,,,B%\n\
         !B%=1\nPRINT \"stored\"\n",
    );
    assert_eq!(out, "  80000002\n");
}

/// The assembler stores its code in User mode too.
#[test]
fn code_assembled_into_memory_user_mode_may_not_touch_aborts() {
    let out = basic(
        "ON ERROR PRINT ~ERR:END\n\
         SYS \"OS_DynamicArea\",0,-1,4096,-1,2,4096,0,0,\"Kept\" TO ,,,B%\n\
         P%=B%:[OPT 0:MOV R0,R0:]\nPRINT \"assembled\"\n",
    );
    assert_eq!(out, "  80000002\n");
}

/// So do the routines `CALL` hands code: `FSTA`, the table's 23rd word,
/// storing a real where User mode may not.
#[test]
fn a_call_s_routine_storing_into_memory_user_mode_may_not_touch_aborts() {
    let out = basic(
        "ON ERROR PRINT ~ERR:END\n\
         SYS \"OS_DynamicArea\",0,-1,4096,-1,2,4096,0,0,\"Kept\" TO ,,,B%\n\
         DIM code% 64\n\
         FOR pass%=0 TO 2 STEP 2:P%=code%\n\
         [OPT pass%\n\
         STMFD R13!,{R14}:MOV R12,R14\n\
         MOV R0,#0:MOV R1,#0:MOV R3,#0:LDR R9,target\n\
         MOV R14,PC:ADD PC,R12,#22*4\n\
         LDMFD R13!,{PC}\n\
         .target EQUD B%\n\
         ]:NEXT\n\
         CALL code%\nPRINT \"stored\"\n",
    );
    assert_eq!(out, "  80000002\n");
}

#[test]
fn sys_passes_a_string_in_any_register_the_first_included() {
    assert_eq!(
        basic("10 SYS \"OS_Write0\",\"first\"\n20 PRINT \" then\"\n"),
        "first then\n"
    );
    assert_eq!(basic("10 R%=7:SYS &2,\"x\":PRINT R%\n"), "x         7\n");
}
