//! Deterministic fuzz harness for BASIC's interpreter and assembler. A
//! program's text is a stranger's. The invariants:
//!
//! * any program of statements drawn from BASIC's keywords, operators and
//!   operands, or of any printable bytes, run by BASIC V and BASIC VI ends,
//!   waits or spends its budget without a panic;
//! * so does one that also overwrites words of BASIC's own workspace and
//!   stack, and rewrites from a function the records waiting on it;
//! * any assembler statement drawn from the mnemonics, their suffixes and
//!   every kind of operand, or of any printable bytes, assembled under any
//!   `OPT` raises an error or moves `P%` and `O%` on by no more than a string
//!   and an alignment, so it lays nothing down outside its block;
//! * an expression worked out in place comes to the value, or the error, the
//!   machine comes to with everything it is working on on the BASIC stack,
//!   where a function called at its end has the machine work it out.
//!
//! Inputs are drawn from a per-run-seeded `Prng`; the smoke sweep runs on a
//! plain `cargo test` and `cargo xtask fuzz --soak` extends it to a
//! wall-clock budget.

mod common;

use std::fmt::Write;

use common::run_within;
use tairix_fuzzseed::Prng;

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 40;

/// The instructions a program may spend: enough for its lines, bounding any
/// loop it makes.
const BUDGET: u64 = 4_000_000;

/// The most bytes one assembler statement may move `P%` or `O%` on: the
/// longest string, after an alignment.
const MOST_LAID: i64 = 255 + 3;

const DIALECTS: [&str; 2] = ["BASIC", "BASIC64"];

const KEYWORDS: &[&str] = &[
    "PRINT",
    "A%=",
    "B$=",
    "C=",
    "D%()=",
    "DIM",
    "FOR",
    "TO",
    "STEP",
    "NEXT",
    "REPEAT",
    "UNTIL",
    "WHILE",
    "ENDWHILE",
    "IF",
    "THEN",
    "ELSE",
    "ENDIF",
    "CASE",
    "OF",
    "WHEN",
    "OTHERWISE",
    "ENDCASE",
    "GOSUB",
    "RETURN",
    "GOTO",
    "PROCa",
    "DEF PROCa",
    "ENDPROC",
    "FNa",
    "DEF FNa",
    "=",
    "LOCAL",
    "DATA",
    "READ",
    "RESTORE",
    "ON",
    "ERROR",
    "OFF",
    "LOCAL ERROR",
    "RESTORE ERROR",
    "LOCAL DATA",
    "RESTORE DATA",
    "END",
    "STOP",
    "CLEAR",
    "SWAP",
    "VDU",
    "COLOUR",
    "GCOL",
    "PLOT",
    "MOVE",
    "DRAW",
    "CLS",
    "CLG",
    "MODE",
    "SOUND",
    "TIME",
    "TIME$",
    "INKEY",
    "EVAL",
    "VAL",
    "STR$",
    "LEFT$(",
    "MID$(",
    "RIGHT$(",
    "INSTR(",
    "LEN",
    "CHR$",
    "ASC",
    "STRING$(",
    "SUM",
    "SGN",
    "ABS",
    "SQR",
    "LN",
    "EXP",
    "SIN",
    "RND",
    "TRUE",
    "FALSE",
    "NOT",
    "AND",
    "OR",
    "EOR",
    "DIV",
    "MOD",
    "^",
    "+",
    "-",
    "*",
    "/",
    "(",
    ")",
    ",",
    ";",
    "'",
    "~",
    "$",
    "?",
    "!",
    "|",
    "@%=",
    "P%",
    "HIMEM",
    "HIMEM=",
    "LOMEM",
    "LOMEM=",
    "END=",
    "PAGE",
    "TOP",
    "LIST",
    "LOCAL E$()",
    "DIM E$(2)",
    "OVERLAY E$()",
    "LIBRARY",
    "TRACE ON",
    "TRACE OFF",
    "TRACE PROC",
    "[",
    "]",
    "OPT 2",
    "MOV R0,#1",
    "SYS",
    "CALL",
    "USR",
    "LET",
    "REM",
    "QUIT",
    "BGET#",
    "BPUT#",
    "OPENIN",
    "CLOSE#",
    "EXT#",
    "PTR#",
    "EOF#",
    "LVAR",
    "WIDTH",
    "COUNT",
    "POS",
    "VPOS",
    "TAB(",
    "SPC",
    "ERR",
    "ERL",
    "REPORT",
    "REPORT$",
    "DEG",
    "RAD",
    "PI",
    "INT",
    "MOUSE",
    "TINT",
    "ELLIPSE",
    "RECTANGLE",
    "FILL",
    "CIRCLE",
    "LINE",
    "ORIGIN",
    "OSCLI",
    "RENUMBER",
    "DELETE",
    "AUTO",
    "HELP",
];

const OPERANDS: &[&str] = &[
    "0",
    "1",
    "-1",
    "2.5",
    "1E10",
    "&FF",
    "%101",
    "&7FFFFFFF",
    "-2147483648",
    "\"text\"",
    "\"\"",
    "A%",
    "B$",
    "C",
    "D%(1)",
    "x",
    "y$",
    "z%",
    "FNa",
    "TRUE",
    "(1)",
    "(",
    ")",
    "1,2",
    "\"a\",\"b\"",
    "#1",
    "#0",
    "255",
    "65280",
    "&8000",
    "PAGE",
    "HIMEM+4",
];

const STEMS: &[&str] = &[
    "MOV", "MVN", "ADD", "ADC", "SUB", "SBC", "RSB", "RSC", "AND", "ORR", "EOR", "BIC", "CMP",
    "CMN", "TST", "TEQ", "MUL", "MLA", "MLS", "UMULL", "SMLAL", "SMLABB", "LDR", "STR", "LDM",
    "STM", "LDRD", "STRD", "LDREX", "STREX", "SWP", "B", "BL", "BX", "BLX", "SWI", "SVC", "BKPT",
    "SMC", "HVC", "ERET", "ADR", "MRS", "MSR", "CLZ", "QADD", "SSAT", "USAT16", "SXTB", "UXTAH",
    "PKHBT", "SEL", "REV", "RBIT", "BFI", "BFC", "UBFX", "MOVW", "MOVT", "SDIV", "PLD", "PLI",
    "DMB", "DSB", "ISB", "CLREX", "CPSID", "SETEND", "SRSDB", "RFEIA", "NOP", "YIELD", "WFE",
    "SEV", "SEVL", "DBG", "UDF", "PUSH", "POP", "LDF", "STF", "LFM", "SFM", "ADF", "MUF", "DVF",
    "RDF", "MVF", "ABS", "SIN", "FIX", "FLT", "CMF", "CNFE", "WFS", "RFS", "LDC", "STC", "LDC2",
    "MCR", "MRC", "MCRR", "MRRC", "CDP", "CDP2", "VADD", "VSUB", "VMUL", "VMLA", "VFMA", "VDIV",
    "VSQRT", "VABS", "VNEG", "VMOV", "VMVN", "VORR", "VBIC", "VCVT", "VCVTR", "VCMP", "VCMPE",
    "VLDR", "VSTR", "VLDM", "VSTM", "VPUSH", "VPOP", "VMRS", "VMSR", "VDUP", "VEXT", "VZIP",
    "VTRN", "VTBL", "VLD1", "VLD2", "VST3", "VST4", "VSHL", "VSHR", "VQSHL", "VRSHL", "VQRSHRN",
    "VMULL", "VMOVL", "VQMOVN", "VRECPE", "VRSQRTS", "VRINTZ", "VSEL", "VMAXNM", "VCNT", "CRC32B",
    "CRC32CW", "LDA", "STL", "LDAEX", "STLEXD", "EQUB", "EQUW", "EQUD", "EQUS", "EQUFS", "EQUFD",
    "EQUFE", "DCB", "DCW", "DCD", "DCFS", "DCFD", "DCFE", "ALIGN", "OPT", "=",
];

const SUFFIXES: &[&str] = &[
    "", "", "", "EQ", "NE", "CS", "MI", "VS", "HI", "GE", "LT", "LE", "AL", "NV", "S", "B", "H",
    "SB", "T", "D", "IA", "DB", "FD", "EA", ".F32", ".F64", ".I8", ".I16", ".I32", ".I64", ".S16",
    ".U32", ".P8", ".F32.S32", ".F64.F32", ".U32.F32", ".32", ".8", "P", "E", "Z", "M", "SZ",
];

const ASM_OPERANDS: &[&str] = &[
    "R0",
    "R1",
    "R7",
    "R13",
    "R15",
    "PC",
    "LR",
    "SP",
    "R16",
    "S0",
    "S31",
    "S32",
    "S100",
    "D0",
    "D16",
    "D31",
    "D32",
    "Q0",
    "Q15",
    "F0",
    "F7",
    "F8",
    "C0",
    "C15",
    "CP15",
    "P15",
    "#0",
    "#1",
    "#-1",
    "#&FF",
    "#&100",
    "#257",
    "#&F000000F",
    "#1E10",
    "#0.5",
    "#-2",
    "#3",
    "#&FFFF",
    "#&7FFFFFFF",
    "#&80000000",
    "#&FFFFFFFF",
    "[R0]",
    "[R0,#4]",
    "[R0,#-4]!",
    "[R0],#4",
    "[R0,#&7FFFFFFF]",
    "[R0,R1,LSL #2]",
    "[R1,-R2]",
    "[PC,#8]",
    "[R0,#1024]",
    "[R0@64]",
    "{R0-R3}",
    "{R0,R2,R14}^",
    "{}",
    "{R5-R2}",
    "{S0-S3}",
    "{S25-S186}",
    "{D0-D15}",
    "{D0-D16}",
    "{D0[1],D1[1]}",
    "{D0[]}",
    "D0[1]",
    "LSL #3",
    "ASR #32",
    "ROR R2",
    "RRX",
    "LSL #33",
    "0",
    "1",
    "&8000",
    "P%",
    "P%+8",
    "x%",
    "y",
    "\"text\"",
    "\"\"",
    "1+2",
    "(4)",
    "TRUE",
    "CPSR",
    "SPSR_fc",
    "CPSR_all",
    "APSR_nzcv",
    "FPSCR",
    "FPEXC",
    "SY",
    "ISH",
    "BE",
    "LE",
    "#8",
    "-R3",
    "R0!",
    "IA",
    "!",
    "^",
];

const LABELS: &[&str] = &[".a", ".b%", ".c ", ".d.", "\\ note", "; note", "REM note"];

/// Any printable text, at most `most` bytes, colons and all.
fn printable(rng: &mut Prng, most: usize) -> String {
    let length = rng.at_most(most);
    (0..length)
        .map(|_| char::from(0x20 + rng.next_u8() % 0x5F))
        .collect()
}

/// A statement of BASIC: a keyword and its operands, or printable bytes.
fn statement(rng: &mut Prng) -> String {
    if rng.below(8) == 0 {
        return printable(rng, 24);
    }
    let mut out = String::from(*rng.pick(KEYWORDS));
    for _ in 0..rng.at_most(3) {
        out.push(' ');
        out.push_str(rng.pick(OPERANDS));
        if rng.below(3) == 0 {
            out.push_str(rng.pick(KEYWORDS));
        }
    }
    out
}

/// An assembler statement: a stem, suffixes and operands, perhaps with a
/// label or a comment; or printable bytes, but for the brackets that would
/// leave the block or open another.
fn instruction(rng: &mut Prng) -> String {
    if rng.below(10) == 0 {
        return printable(rng, 32).replace(['[', ']'], "(");
    }
    let mut out = String::new();
    if rng.below(6) == 0 {
        out.push_str(rng.pick(LABELS));
        out.push(' ');
    }
    out.push_str(rng.pick(STEMS));
    for _ in 0..rng.at_most(2) {
        out.push_str(rng.pick(SUFFIXES));
    }
    let count = rng.at_most(4);
    for n in 0..count {
        out.push_str(if n == 0 {
            " "
        } else {
            rng.pick(&[",", ", ", " ", ",,"])
        });
        out.push_str(rng.pick(ASM_OPERANDS));
    }
    if rng.below(12) == 0 {
        out.push_str(rng.pick(LABELS));
    }
    out
}

/// A program of BASIC's statements, each line's errors sending it on to the
/// next.
fn program(rng: &mut Prng) -> String {
    let lines = 2 + rng.below(10);
    let last = 10 * (lines + 1);
    let mut text = format!("10 ON ERROR IF ERL<{last} THEN GOTO ERL+10 ELSE END\n");
    for n in 2..=lines + 1 {
        let statements: Vec<String> = (0..=rng.below(4)).map(|_| statement(rng)).collect();
        let _ = writeln!(text, "{} {}", 10 * n, statements.join(":"));
    }
    text
}

/// A program assembling `count` statements, each in a block of its own
/// under a random `OPT`, printing how far each moved `P%` and `O%`. The
/// first always assembles, so every run checks at least one move.
fn assembly(rng: &mut Prng, count: usize) -> String {
    let mut text = String::from("10 DIM C% 600:L%=C%+600:ON ERROR PRINT \"#E\";ERR:GOTO ERL+10\n");
    for n in 0..count {
        let opt = 2 * rng.below(8);
        let statement = if n == 0 {
            String::from("MOV R0,#1")
        } else {
            instruction(rng)
        };
        let _ = writeln!(
            text,
            "{} P%=C%:O%=C%+300:[OPT {opt}:{statement}:]:PRINT \"#P\";P%-C%;\" \";O%-C%-300",
            20 + 10 * n,
        );
    }
    let _ = writeln!(text, "{} END", 20 + 10 * count);
    text
}

fn check_program(rng: &mut Prng, hostile: bool) {
    let text = if hostile {
        hostile_program(rng)
    } else {
        program(rng)
    };
    for basic in DIALECTS {
        let _ = run_within(basic, &text, b"", BUDGET);
    }
}

/// The values a hostile statement writes over a word of BASIC's.
const HOSTILE_VALUES: &[&str] = &[
    "-1",
    "0",
    "1",
    "4",
    "10",
    "255",
    "&FFFF",
    "&10000",
    "&FFFFFFFC",
    "&7FFFFFFF",
    "&80000000",
    "PAGE",
    "TOP",
    "HIMEM",
    "HIMEM-8",
    "LOMEM",
    "&8000",
];

/// Statements whose waiting records `FNz` may rewrite, `@` its call.
const WAITING: &[&str] = &[
    "PRINT LEFT$(\"ab\",@)",
    "MOVE 0,@",
    "SYS \"OS_WriteC\",@",
    "PROCp(@)",
    "A%=INSTR(\"abc\",\"b\",@)",
    "SYS \"OS_WriteC\",65 TO B%(@)",
    "MOUSE X%,Y%,B%(@)",
    "CALL C%,B%(@)",
    "A$=MID$(\"abc\",2,@)",
    "FOR I%=1 TO 2:X=@:NEXT",
    "REPEAT:X=@:UNTIL TRUE",
    "WHILE @=0:ENDWHILE",
    "RESTORE +@",
    "ON @ GOTO 20,30",
    "Z$=STRING$(@,\"x\")",
    "VDU @",
    "B%()=@",
    "END=@",
];

/// A program of [`statement`]s among others that overwrite a word of BASIC's
/// registers, workspace or stack, or rewrite from `FNz` a word above its
/// frame, where the records waiting on it lie.
fn hostile_program(rng: &mut Prng) -> String {
    let lines = 2 + rng.below(10);
    let last = 10 * (lines + 1);
    let mut text = format!("10 ON ERROR IF ERL<{last} THEN GOTO ERL+10 ELSE END\n");
    for n in 2..=lines + 1 {
        let statements: Vec<String> = (0..=rng.below(3))
            .map(|_| {
                let value = rng.pick(HOSTILE_VALUES);
                match rng.below(6) {
                    0 => {
                        let at = match rng.below(3) {
                            0 => 0x8700 + 4 * rng.below(0x15),
                            1 => 0x866C + 4 * rng.below(0x11),
                            _ => 0x8400 + 4 * rng.below(0x48),
                        };
                        format!("!&{at:X}={value}")
                    }
                    1 => format!("!(HIMEM-{})={value}", 4 * (1 + rng.below(32))),
                    2 | 3 => {
                        let call = format!("FNz({},{value})", 4 * rng.below(48));
                        rng.pick(WAITING).replace('@', &call)
                    }
                    _ => statement(rng),
                }
            })
            .collect();
        let _ = writeln!(text, "{} {}", 10 * n, statements.join(":"));
    }
    let _ = writeln!(text, "900 END");
    let _ = writeln!(
        text,
        "910 DEF FNz(K%,V%):LOCAL B%:DIM B% LOCAL 0:B%!K%=V%:=1"
    );
    let _ = writeln!(text, "920 DEF PROCp(A):ENDPROC");
    text.insert_str(0, "1 DIM B%(70),C% 8:!C%=&E1A0F00E\n");
    text
}

/// The moves of `P%` and `O%` checked.
fn check_assembly(rng: &mut Prng) -> u64 {
    let text = assembly(rng, 16);
    let mut checked = 0;
    for basic in DIALECTS {
        let run = run_within(basic, &text, b"", BUDGET);
        let printed = run.text();
        for line in printed.lines().filter_map(|l| l.strip_prefix("#P")) {
            let moved: Vec<i64> = line
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect();
            assert!(
                moved.len() == 2 && moved.iter().all(|m| (0..=MOST_LAID).contains(m)),
                "{basic} moved P% and O% on by {line:?} in\n{text}"
            );
            checked += 1;
        }
    }
    checked
}

/// Numbers an expression ends in: literals of every spelling, at the edges of
/// both dialects' types, variables and constants, one that was never made.
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "7",
    "255",
    "32768",
    "2147483647",
    "213909504",
    "99999999999",
    "1.5",
    ".1",
    "3.25E3",
    "1E9",
    "1E-5",
    "&FF",
    "&80000000",
    "&FFFFFFFF",
    "%1011",
    "A%",
    "B%",
    "Z%",
    "@%",
    "C",
    "D",
    "E",
    "unmade",
    "unmade%",
    "PI",
    "TRUE",
    "FALSE",
    "M%?3",
    "M%!4",
    "POS",
    "RND(6)",
    "RND(1)",
];
/// Strings an expression ends in.
const STRINGS: &[&str] = &["\"\"", "\"abc\"", "\"-12.5E1x\"", "A$", "B$", "$(M%+8)"];
/// What an operand follows.
const PREFIXES: &[&str] = &[
    "-", "+", "NOT ", "ABS", "SGN", "INT", "SQR", "SIN", "COS", "TAN", "ATN", "ASN", "ACS", "LN",
    "LOG", "EXP", "DEG", "RAD",
];
const OPERATORS: &[&str] = &[
    "+", "-", "*", "/", " DIV ", " MOD ", "^", " AND ", " OR ", " EOR ", "=", "<>", "<", ">", "<=",
    ">=", "<<", ">>", ">>>",
];
const COMPARISONS: &[&str] = &["=", "<>", "<", ">", "<=", ">="];

/// Calls of a function given the wrong number of arguments.
const MISCOUNTED: &[&str] = &[
    "INSTR(A$)",
    "LEN(LEFT$(A$,1,1))",
    "LEN(MID$(A$))",
    "LEN(STRING$(2))",
    "INSTR(A$,B$,1,1)",
];

/// Expressions of shapes a random one seldom takes: comparisons of strings
/// among others of numbers, looser and tighter operators about them, and one
/// more comparison than an expression has.
const SHAPES: &[&str] = &[
    "A$=\"hello\" AND A%=7",
    "A%=7 AND A$=\"hello\"",
    "A$=\"hello\" AND A$<B$ OR A%>B%",
    "A$<B$ EOR 5>3 AND A$>B$",
    "NOT A%=7 OR A$=\"hello\"",
    "1+(A$=\"hello\")*2^3-1",
    "A$=\"hello\"=TRUE",
    "1=1=1",
    "A$=\"hello\"+1",
    "1+A$=\"hello\"",
    "2*3+4*5-6 DIV 4 MOD 3^2",
    "-2^2+-A%*-1",
    "1<<2+1>>1",
    "COSRND(7)*FALSE",
];

/// Whether the first operand of `expression` is certainly a string, none
/// where a bracket hides what it is.
fn leads_with_text(expression: &str) -> Option<bool> {
    const TEXTS: &[&str] = &[
        "\"", "A$", "B$", "c$(", "$(", "CHR$", "STR$", "LEFT$", "RIGHT$", "MID$", "STRING$",
    ];
    (!expression.starts_with('(')).then(|| TEXTS.iter().any(|text| expression.starts_with(text)))
}

/// A numeric expression nested at most `depth` deeper, now and then of a
/// string where a number belongs.
fn numeric(rng: &mut Prng, depth: usize) -> String {
    if depth == 0 {
        return String::from(*rng.pick(NUMBERS));
    }
    let depth = depth - 1;
    // A subscript, mostly within what it picks from.
    let index = |rng: &mut Prng, most: usize| match rng.below(12) {
        0 => numeric(rng, depth),
        _ => rng.below(most + 1).to_string(),
    };
    // An offset always within the block, beside which two programs differ.
    let offset = |rng: &mut Prng| match rng.below(4) {
        0 => format!("(({}) AND 47)", numeric(rng, depth)),
        _ => rng.below(48).to_string(),
    };
    match rng.below(22) {
        0..=5 => {
            let (left, op) = (numeric(rng, depth), *rng.pick(OPERATORS));
            format!("{left}{op}{}", numeric(rng, depth))
        }
        6 | 7 => format!("({})", numeric(rng, depth)),
        8..=10 => format!("{}{}", rng.pick(PREFIXES), numeric(rng, depth.min(1))),
        11 => format!("a%({})", index(rng, 5)),
        12 => format!("b({})", index(rng, 5)),
        13 => format!("c({},{})", index(rng, 3), index(rng, 4)),
        14 => format!("{}(M%+{})", rng.pick(&["?", "!", "|"]), offset(rng)),
        15 => format!("M%{}{}", rng.pick(&["?", "!"]), offset(rng)),
        16 => format!("{}({})", rng.pick(&["LEN", "ASC", "VAL"]), text(rng, depth)),
        17 => format!("INSTR({},{})", text(rng, depth), text(rng, depth)),
        18 => format!(
            "INSTR({},{},{})",
            text(rng, depth),
            text(rng, depth),
            index(rng, 4)
        ),
        19 => format!(
            "{}{}{}",
            text(rng, depth),
            rng.pick(COMPARISONS),
            text(rng, depth)
        ),
        20 if rng.below(6) == 0 => text(rng, depth),
        21 if rng.below(8) == 0 => String::from(*rng.pick(MISCOUNTED)),
        _ => String::from(*rng.pick(NUMBERS)),
    }
}

/// A string expression, as [`numeric`] makes a number's.
fn text(rng: &mut Prng, depth: usize) -> String {
    if depth == 0 {
        return String::from(*rng.pick(STRINGS));
    }
    let depth = depth - 1;
    match rng.below(14) {
        0..=2 => format!("{}+{}", text(rng, depth), text(rng, depth)),
        3 => format!("CHR$({})", numeric(rng, depth)),
        4 => format!("STR$({})", numeric(rng, depth)),
        5 => format!("STR$~({})", numeric(rng, depth)),
        6 => format!("LEFT$({},{})", text(rng, depth), numeric(rng, depth)),
        7 => format!("RIGHT$({},{})", text(rng, depth), numeric(rng, depth)),
        8 => format!("{}({})", rng.pick(&["LEFT$", "RIGHT$"]), text(rng, depth)),
        9 => format!("MID$({},{})", text(rng, depth), numeric(rng, depth)),
        10 => format!(
            "MID$({},{},{})",
            text(rng, depth),
            numeric(rng, depth),
            numeric(rng, depth)
        ),
        11 => format!("STRING$({},{})", rng.below(9), text(rng, depth)),
        12 => format!("c$({})", rng.below(7)),
        _ => String::from(*rng.pick(STRINGS)),
    }
}

/// An expression, whether it is a string's, and the calls that have the
/// machine work it out: before it and after.
struct Compared {
    string: bool,
    expression: String,
    before: &'static str,
    after: &'static str,
}

impl Compared {
    /// `expression`, a number, with the call before it.
    fn bare(expression: &str) -> Self {
        let text = leads_with_text(expression) == Some(true);
        Self {
            string: false,
            expression: expression.to_string(),
            before: if text { "FNe+" } else { "FNz+" },
            after: "",
        }
    }

    /// An expression of `rng`'s: on its own where what it begins with says
    /// which function may go before it, else bracketed with one after it.
    fn of(rng: &mut Prng) -> Self {
        let string = rng.below(3) == 0;
        let depth = 1 + rng.at_most(3);
        let made = if string {
            text(rng, depth)
        } else {
            numeric(rng, depth)
        };
        // Now and then deeper than any is worked out in place.
        let brackets = if rng.below(12) == 0 { 14 } else { 0 };
        let (expression, before, after) = match leads_with_text(&made) {
            Some(text) if brackets == 0 && rng.below(2) == 0 => {
                (made, if text { "FNe+" } else { "FNz+" }, "")
            }
            _ => {
                let (open, close) = ("(".repeat(brackets), ")".repeat(brackets));
                let after = if string { "+FNe" } else { "*FNo" };
                (format!("({open}{made}{close})"), "", after)
            }
        };
        Self {
            string,
            expression,
            before,
            after,
        }
    }

    /// It as a program spells it, `called` to have the machine work it out.
    fn spelt(&self, called: bool) -> String {
        if called {
            format!("{}{}{}", self.before, self.expression, self.after)
        } else {
            self.expression.clone()
        }
    }
}

/// A program printing what each of `expressions` comes to and a real's own
/// bytes, or its error's number: worked out in place where it can be, or,
/// `called`, by the machine.
fn worked(expressions: &[Compared], called: bool) -> String {
    let mut program = String::from(
        "10 DIM M% 63,V% 15,a%(5),b(5),c(3,4),c$(5):FOR I%=0 TO 60 STEP 4:M%!I%=I%*&1234567:NEXT\n\
         20 $(M%+8)=\"text in memory\":A%=7:B%=-12345:Z%=&7FFFFFF0:C=2.5:D=-1E7:E=1E-3\n\
         30 A$=\"hello\":B$=\"wide\"+CHR$200:FOR I%=0 TO 5:a%(I%)=I%*I%-3:b(I%)=I%/3:c$(I%)=STR$I%:NEXT\n\
         40 FOR I%=0 TO 3:FOR J%=0 TO 4:c(I%,J%)=I%-J%/7:NEXT:NEXT:I%=RND(-7)\n",
    );
    for (n, compared) in expressions.iter().enumerate() {
        let line = 100 + 10 * n;
        let next = line + 9;
        let spelt = compared.spelt(called);
        let _ = writeln!(program, "{line} ON ERROR PRINT;\"E\";ERR:GOTO {next}");
        let _ = if compared.string {
            writeln!(program, "{} S$={spelt}:PRINT S$;LEN(S$);{spelt}", line + 1)
        } else {
            writeln!(
                program,
                "{} !V%=0:V%!4=0:|V%={spelt}:PRINT;~!V%;\" \";~V%!4;\" \";{spelt}",
                line + 1
            )
        };
        let _ = writeln!(program, "{next} REM");
    }
    program.push_str("9000 END\n9010 DEF FNo=1\n9020 DEF FNz=0\n9030 DEF FNe=\"\"\n");
    program
}

/// `line` with a nought in it whatever its sign, which adding one to it loses in
/// BASIC VI: in the number stored and in the one printed each alone, as an `RND`
/// makes them two draws.
fn unsigned(line: &str) -> String {
    let stored = line.strip_prefix("80000000 0 ");
    let line = stored.map_or_else(|| line.to_string(), |printed| format!("0 0 {printed}"));
    match line.strip_suffix(" -0") {
        Some(stored) => format!("{stored} 0"),
        None => line,
    }
}

#[test]
fn a_nought_loses_its_sign_in_either_number_alone() {
    for line in ["0 0 0", "0 0 -0", "80000000 0 0", "80000000 0 -0"] {
        assert_eq!(unsigned(line), "0 0 0", "{line}");
    }
    assert_eq!(unsigned("80000000 0 -3"), "0 0 -3");
    assert_eq!(unsigned("C0080000 0 -0"), "C0080000 0 0");
    assert_eq!(unsigned("80000000 1 -10"), "80000000 1 -10");
}

/// `expressions` worked out in place and by the machine held to one answer.
fn check_expressions(expressions: &[Compared]) {
    for basic in DIALECTS {
        let [in_place, by_machine]: [Vec<String>; 2] = [false, true].map(|called| {
            let run = run_within(basic, worked(expressions, called), b"", BUDGET);
            run.text().lines().map(unsigned).collect()
        });
        for (compared, (quick, slow)) in expressions.iter().zip(in_place.iter().zip(&by_machine)) {
            assert_eq!(quick, slow, "{basic}, {}", compared.expression);
        }
        assert_eq!(in_place, by_machine, "{basic}");
    }
}

#[test]
fn an_expression_worked_out_in_place_is_what_the_machine_works_out() {
    /// Room in a line for an expression twice over and what is around it.
    const LONGEST: usize = 90;
    let shapes: Vec<Compared> = SHAPES.iter().map(|shape| Compared::bare(shape)).collect();
    check_expressions(&shapes);
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "an_expression_worked_out_in_place_is_what_the_machine_works_out",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    let mut checked = 0;
    loop {
        let expressions: Vec<Compared> = (0..12)
            .map(|_| Compared::of(&mut rng))
            .filter(|compared| compared.expression.len() <= LONGEST)
            .collect();
        check_expressions(&expressions);
        checked += expressions.len();
        iteration += 1;
        match deadline {
            None if iteration >= SMOKE_ITERATIONS => break,
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            _ => {}
        }
    }
    assert!(checked as u64 >= 4 * iteration, "{checked} in {iteration}");
}

#[test]
fn any_program_or_assembler_statement_keeps_its_invariants() {
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "any_program_or_assembler_statement_keeps_its_invariants",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    let mut checked = 0;
    loop {
        check_program(&mut rng, false);
        check_program(&mut rng, true);
        checked += check_assembly(&mut rng);
        iteration += 1;
        match deadline {
            None if iteration >= SMOKE_ITERATIONS => break,
            Some(_) if !tairix_fuzzseed::within_budget(deadline) => break,
            _ => {}
        }
    }
    assert!(
        checked >= 2 * iteration,
        "{checked} moves checked in {iteration} runs"
    );
}
