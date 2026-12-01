//! `cargo xtask nanos-check`: nanoseconds per second are named, never spelled.
//!
//! The one definition is `tairix_abi::time::NANOS_PER_SEC`, a `u32` because it
//! bounds `Time64`'s sub-second field, with its `u64` twin `NANOS_PER_SEC_U64`.
//! Refused wherever they stand: a power of ten worth a billion (`10.pow(9)`,
//! `1000.pow(3)`), the twin derived again from the `u32`, and either name
//! declared anew. A billion literal, integer or float, is refused as an operand
//! of arithmetic, read through brackets, conversions, casts and `?`, and
//! through the line before or after where nothing else is left on that side
//! of it; an integer one also as the whole value of a binding, an assignment
//! or a field, and as an element of a tuple, an array or a match arm on one
//! line. Not examined: a call's argument, a comparison, a negated, shifted or
//! bitwise operand, a returned or tail value, a table across lines, a power
//! with a named base, and a second built from milliseconds. A billion refused
//! that is no conversion, a gigahertz rate or an instant in seconds, is listed
//! in [`EXEMPT`] with its reason, as are the copies `plans/OPEN-DEFECTS.md`
//! D2042 records. Each entry keeps one line, and one no line reads any more
//! fails the check, so the list only shrinks.

use std::path::Path;

use super::source_lex::{lex, Lex, Syntax};
use super::source_tree::{self, Finding};
use crate::children::Children;

/// The definitions themselves, the only lines that may spell them.
const DEFINITIONS: [(&str, &str); 2] = [
    (
        "lib/abi/src/time.rs",
        "pub const NANOS_PER_SEC: u32 = 1_000_000_000;",
    ),
    (
        "lib/abi/src/time.rs",
        "pub const NANOS_PER_SEC_U64: u64 = NANOS_PER_SEC as u64;",
    ),
];

/// This check, which spells what it refuses.
const SELF: &str = "tools/xtask/src/commands/nanos_check.rs";

/// A line the check refuses that stays as it is.
struct Exemption {
    file: &'static str,
    /// The line, trimmed.
    line: &'static str,
    /// Why it stays.
    reason: &'static str,
}

/// The lines that spell a billion and stay.
const EXEMPT: &[Exemption] = &[
    Exemption {
        file: "drivers/clock/rpi_firmware/src/tests.rs",
        line: "fw.arm.min_hz = 1_000_000_000;",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "drivers/clock/rpi_firmware/src/tests.rs",
        line: "fw.arm.max_hz = 1_000_000_000;",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "drivers/clock/rpi_firmware/src/tests.rs",
        line: "fw.arm.hz = 1_000_000_000;",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "drivers/filesystem/udf/src/fields.rs",
        line: "Some(1_000_000_000 - 3600)",
        reason: "an instant a billion seconds in, an hour east",
    },
    Exemption {
        file: "drivers/filesystem/udf/src/fields.rs",
        line: "Some(1_000_000_000 + 5400)",
        reason: "an instant a billion seconds in, an hour and a half west",
    },
    Exemption {
        file: "kernel/arch/x86_64/src/apic_timer.rs",
        line: "tsc_per_second: 1_000_000_000, // 1 GHz",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "kernel/core/src/cpufreq/tests.rs",
        line: "const SCRIPTED_REFERENCE_HZ: u64 = 1_000_000_000;",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "kernel/tairix-kernel/src/x86_64/arch_wrapper.rs",
        line: "tsc_per_second: 1_000_000_000,",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "lib/clock/src/controller_tests.rs",
        line: "const EXACT_MOST_HZ: u64 = 1_000_000_000;",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "lib/net/src/wsd_tests.rs",
        line: "let mut instances = [2_000_000_000, 1_000_000_000, 5].into_iter();",
        reason: "WS-Discovery instance numbers",
    },
    Exemption {
        file: "tests/integration/irq_qemu_x86_64/src/main.rs",
        line: "const WAIT_BUDGET_CYCLES: u64 = 1_000_000_000;",
        reason: "a budget in counter cycles",
    },
    Exemption {
        file: "tests/integration/ps2_input_qemu_x86_64/src/main.rs",
        line: "const WAIT_BUDGET_CYCLES: u64 = 1_000_000_000;",
        reason: "a budget in counter cycles",
    },
    Exemption {
        file: "tests/integration/syscall_dispatch_qemu/src/main.rs",
        line: "tsc_per_second: 1_000_000_000,",
        reason: "a gigahertz rate",
    },
    Exemption {
        file: "userland/apps/df/src/client.rs",
        line: "(1_000_000_000, \"GB\"),",
        reason: "a decimal gigabyte",
    },
    Exemption {
        file: "userland/apps/patience/src/stats.rs",
        line: "pub const MOST_SCORE: i64 = 1_000_000_000;",
        reason: "a score bound",
    },
    Exemption {
        file: "userland/apps/pcemu/src/app/library_tests.rs",
        line: "let host = 1_000_000_000;",
        reason: "an instant a billion seconds in",
    },
    Exemption {
        file: "userland/games/wintersun/app/src/budget.rs",
        line: "const NS_PER_SEC: u64 = tairix_abi::time::NANOS_PER_SEC as u64;",
        reason: "D2042, logged: WinterSun's work is taken elsewhere",
    },
    Exemption {
        file: "userland/games/wintersun/app/src/budget_tests.rs",
        line: "full_ps: ms * 1_000_000_000 / BASELINE_PIXELS,",
        reason: "picoseconds in a millisecond",
    },
    Exemption {
        file: "userland/games/wintersun/app/src/pacing.rs",
        line: "const NS_PER_SEC: u64 = tairix_abi::time::NANOS_PER_SEC as u64;",
        reason: "D2042, logged: WinterSun's work is taken elsewhere",
    },
    Exemption {
        file: "userland/games/wintersun/app/src/pacing_tests.rs",
        line: "const NS: u64 = 1_000_000_000;",
        reason: "D2042, logged: WinterSun's work is taken elsewhere",
    },
    Exemption {
        file: "userland/games/wintersun/app/tests/proptest_model.rs",
        line: "let cap = MAX_CATCHUP_NS * u64::from(self.pacer.rate().hz()) / 1_000_000_000;",
        reason: "D2042, logged: WinterSun's work is taken elsewhere",
    },
    Exemption {
        file: "userland/games/wintersun/figure/src/actor.rs",
        line: "let seconds = nanos as f64 / 1e9;",
        reason: "D2042, logged: WinterSun's work is taken elsewhere",
    },
    Exemption {
        file: "userland/gui/screensavers/raytrace/src/engine.rs",
        line: "pub(super) const STRETCH_NS: u64 = 1_000_000_000;",
        reason: "D2042, logged: the ray tracer's work is taken elsewhere",
    },
];

/// The methods whose argument scales or offsets their receiver.
const ARITHMETIC: &[&str] = &[
    "saturating_mul",
    "checked_mul",
    "wrapping_mul",
    "overflowing_mul",
    "strict_mul",
    "unchecked_mul",
    "saturating_div",
    "checked_div",
    "wrapping_div",
    "overflowing_div",
    "strict_div",
    "div_euclid",
    "checked_div_euclid",
    "wrapping_div_euclid",
    "overflowing_div_euclid",
    "strict_div_euclid",
    "div_ceil",
    "div_floor",
    "rem_euclid",
    "checked_rem_euclid",
    "wrapping_rem_euclid",
    "overflowing_rem_euclid",
    "strict_rem_euclid",
    "checked_rem",
    "wrapping_rem",
    "overflowing_rem",
    "strict_rem",
    "next_multiple_of",
    "checked_next_multiple_of",
    "is_multiple_of",
    "saturating_add",
    "checked_add",
    "wrapping_add",
    "overflowing_add",
    "strict_add",
    "unchecked_add",
    "saturating_add_signed",
    "checked_add_signed",
    "wrapping_add_signed",
    "saturating_sub",
    "checked_sub",
    "wrapping_sub",
    "overflowing_sub",
    "strict_sub",
    "unchecked_sub",
    "saturating_sub_unsigned",
    "abs_diff",
];

/// The calls whose argument is still the value they convert.
const CONVERSIONS: [&str; 2] = ["from", "try_from"];

/// Every conversion by the bare number, and every copy of the constant, in the
/// workspace rooted at `root`, but for the lines [`EXEMPT`] keeps.
pub fn scan(root: &Path, children: &Children) -> Result<Vec<Finding>, String> {
    let mut found = Vec::new();
    source_tree::for_each_file(root, children, "nanos-check", |path, rel, name| {
        if source_tree::is_rust(name) && rel != SELF {
            let src = std::fs::read_to_string(path)
                .map_err(|e| format!("nanos-check: cannot read {}: {e}", path.display()))?;
            scan_source(rel, &src, &mut found);
        }
        Ok(())
    })?;
    let mut out = excuse(found, EXEMPT);
    source_tree::sort(&mut out);
    Ok(out)
}

/// `found` without the lines `exempt` keeps, each entry keeping one, and with
/// each entry no line reads any more.
fn excuse(found: Vec<Finding>, exempt: &[Exemption]) -> Vec<Finding> {
    let mut read = vec![false; exempt.len()];
    let mut out = Vec::new();
    for finding in found {
        match (0..exempt.len())
            .find(|&k| !read[k] && exempt[k].file == finding.path && exempt[k].line == finding.text)
        {
            Some(entry) => read[entry] = true,
            None => out.push(finding),
        }
    }
    for (entry, _) in exempt.iter().zip(read).filter(|&(_, read)| !read) {
        out.push(Finding {
            path: entry.file.to_string(),
            line: 0,
            text: format!(
                "no line reads this exemption ({}) any more: {}",
                entry.reason, entry.line
            ),
        });
    }
    out
}

fn scan_source(rel: &str, src: &str, out: &mut Vec<Finding>) {
    let lines: Vec<&str> = src.lines().collect();
    let mut state = Lex::default();
    let codes: Vec<String> = lines
        .iter()
        .map(|line| lex(line, &mut state, Syntax::Rust).code)
        .collect();
    for (index, line) in lines.iter().enumerate() {
        let defined = DEFINITIONS
            .iter()
            .any(|&(file, text)| file == rel && line.trim() == text);
        let code = &codes[index];
        let around = Around {
            prev: index.checked_sub(1).map_or("", |k| codes[k].as_str()),
            code,
            next: codes.get(index + 1).map_or("", String::as_str),
        };
        if !defined && (spelled(around) || powers(code) || copies(code) || rederives(code)) {
            out.push(Finding::at(rel, index, line));
        }
    }
}

/// A line's code and its neighbours', so an expression rustfmt wrapped reads
/// whole.
#[derive(Clone, Copy)]
struct Around<'a> {
    prev: &'a str,
    code: &'a str,
    next: &'a str,
}

/// How a billion is spelled.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Integer,
    Float,
}

/// Each numeric literal in `code` worth a billion: the byte range of its
/// digits, exponent and suffix, and how it is spelled.
fn billions(code: &str) -> Vec<(usize, usize, Kind)> {
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    let mut k = 0;
    while k < bytes.len() {
        let starts = bytes[k].is_ascii_digit()
            && (k == 0 || !(is_ident_byte(bytes[k - 1]) || bytes[k - 1] == b'.'));
        if !starts {
            k += 1;
            continue;
        }
        let end = literal_end(bytes, k);
        if let Some(kind) = billion(&code[k..end]) {
            found.push((k, end, kind));
        }
        k = end.max(k + 1);
    }
    found
}

/// Where the numeric literal starting at `start` ends, as Rust lexes one: a
/// `.` begins a fraction only where no field, method or range follows it.
fn literal_end(bytes: &[u8], start: usize) -> usize {
    let digits = |from: usize| {
        (from..bytes.len())
            .find(|&e| !(bytes[e].is_ascii_digit() || bytes[e] == b'_'))
            .unwrap_or(bytes.len())
    };
    let mut end = digits(start);
    if bytes.get(end) == Some(&b'.')
        && !bytes
            .get(end + 1)
            .is_some_and(|&b| b == b'.' || b == b'_' || b.is_ascii_alphabetic())
    {
        end = digits(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        if bytes.get(end + 1 + sign).is_some_and(u8::is_ascii_digit) {
            end = digits(end + 1 + sign);
        }
    }
    (end..bytes.len())
        .find(|&e| !is_ident_byte(bytes[e]))
        .unwrap_or(bytes.len())
}

/// How the literal `token` spells a billion, or `None` where it is worth
/// anything else.
fn billion(token: &str) -> Option<Kind> {
    let (number, suffix) = split_suffix(token);
    let kind = if number.contains(['.', 'e', 'E']) || suffix.starts_with('f') {
        Kind::Float
    } else {
        Kind::Integer
    };
    worth(token, "1", 9).then_some(kind)
}

/// Whether the decimal literal `token` is worth `significant` × 10^`scale`,
/// however it is spelled.
fn worth(token: &str, significant: &str, scale: i64) -> bool {
    let (number, _) = split_suffix(token.trim());
    let digits: String = number.chars().filter(|&c| c != '_').collect();
    decimal(&digits).is_some_and(|(digits, power)| digits == significant && power == scale)
}

/// `digits`, a decimal literal bare of underscores and suffix, as its
/// significant digits and the power of ten they scale by, one form for every
/// spelling of a value; `None` where it is no decimal.
fn decimal(digits: &str) -> Option<(String, i64)> {
    let (mantissa, exponent) = match digits.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (digits, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let all = format!("{whole}{fraction}");
    let significant = all.trim_start_matches('0');
    let trimmed = significant.trim_end_matches('0');
    let zeros = i64::try_from(significant.len() - trimmed.len()).ok()?;
    let places = i64::try_from(fraction.len()).ok()?;
    let power = exponent.checked_add(zeros)?.checked_sub(places)?;
    Some((trimmed.to_string(), power))
}

/// `token` split before its type suffix.
fn split_suffix(token: &str) -> (&str, &str) {
    const SUFFIXES: [&str; 14] = [
        "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
        "f32", "f64",
    ];
    SUFFIXES
        .iter()
        .find_map(|suffix| {
            token
                .strip_suffix(suffix)
                .map(|number| (number.trim_end_matches('_'), *suffix))
        })
        .unwrap_or((token, ""))
}

/// Whether a billion on `around.code` scales a value or stands for a span.
fn spelled(around: Around<'_>) -> bool {
    let code = around.code;
    billions(code).into_iter().any(|(start, end, kind)| {
        let (before, opened) = unwrapped_before(&code[..start]);
        let after = unwrapped_after(&code[end..], opened);
        let before = if before.is_empty() && opened == 0 {
            around.prev.trim_end()
        } else {
            before
        };
        let after = if after.is_empty() && opened == 0 {
            around.next.trim_start()
        } else {
            after
        };
        operand(before, after, around.prev)
            || (kind == Kind::Integer && (whole_value(before, after) || element(code, start, end)))
    })
}

/// The code before an operand, read back over the brackets that group it and
/// the conversions that carry it, and how many it opened.
fn unwrapped_before(mut before: &str) -> (&str, usize) {
    let mut opened = 0;
    loop {
        before = before.trim_end();
        let Some(call) = before.strip_suffix('(') else {
            return (before, opened);
        };
        let callee = call.trim_end();
        let name_len = callee
            .bytes()
            .rev()
            .take_while(|&b| is_ident_byte(b))
            .count();
        let name = &callee[callee.len() - name_len..];
        if name.is_empty() && !callee.ends_with(['!', '>', ')', ']']) {
            before = callee;
        } else if CONVERSIONS.contains(&name) && callee[..callee.len() - name_len].ends_with("::") {
            before = path_head(&callee[..callee.len() - name_len]);
        } else {
            return (before, opened);
        }
        opened += 1;
    }
}

/// `path`, which ends in `::`, without the type path before it.
fn path_head(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut end = path.len();
    while bytes[..end].ends_with(b"::") {
        let segment = bytes[..end - 2]
            .iter()
            .rev()
            .take_while(|&&b| is_ident_byte(b))
            .count();
        end -= 2 + segment;
    }
    &path[..end]
}

/// The code after an operand, read on past the casts and `?` it takes and the
/// brackets it closed of the `opened` before it.
fn unwrapped_after(mut after: &str, mut opened: usize) -> &str {
    loop {
        after = after.trim_start();
        if opened > 0 {
            if let Some(rest) = after.strip_prefix(')') {
                after = rest;
                opened -= 1;
                continue;
            }
        }
        if let Some(rest) = after.strip_prefix('?') {
            after = rest;
            continue;
        }
        match after
            .strip_prefix("as")
            .filter(|rest| rest.starts_with(char::is_whitespace))
        {
            Some(rest) => {
                let rest = rest.trim_start();
                let ty = rest.bytes().take_while(|&b| is_ident_byte(b)).count();
                after = &rest[ty..];
            }
            None => return after,
        }
    }
}

/// Whether the text either side makes the literal between an operand of
/// arithmetic; `prev` is the line before, where rustfmt leaves the left
/// operand of an operator it breaks the line at.
fn operand(before: &str, after: &str, prev: &str) -> bool {
    let binary_minus = before.strip_suffix('-').is_some_and(|left| {
        let left = left.trim_end();
        let left = if left.is_empty() {
            prev.trim_end()
        } else {
            left
        };
        !left.ends_with('-') && ends_an_operand(left)
    });
    before.ends_with(['*', '/', '%', '+'])
        || ["*=", "/=", "%=", "+=", "-="]
            .iter()
            .any(|op| before.ends_with(op))
        || binary_minus
        || opens_arithmetic(before)
        || (after.starts_with(['*', '/', '%', '+', '-']) && !after.starts_with("->"))
        || calls_arithmetic(after)
}

/// Whether `text` ends in what a binary operator can follow: a value, not a
/// keyword that a unary minus begins the operand of.
fn ends_an_operand(text: &str) -> bool {
    const BEFORE_A_VALUE: [&str; 8] = [
        "return", "break", "yield", "in", "if", "while", "match", "else",
    ];
    let name_len = text.bytes().rev().take_while(|&b| is_ident_byte(b)).count();
    let name = &text[text.len() - name_len..];
    match text.bytes().next_back() {
        Some(b')' | b']' | b'}') => true,
        Some(b) if is_ident_byte(b) => !BEFORE_A_VALUE.contains(&name),
        _ => false,
    }
}

/// Whether `text` ends in an open call to one of [`ARITHMETIC`]'s methods.
fn opens_arithmetic(text: &str) -> bool {
    text.strip_suffix('(').is_some_and(|call| {
        let name_len = call.bytes().rev().take_while(|&b| is_ident_byte(b)).count();
        let (receiver, name) = call.split_at(call.len() - name_len);
        receiver.ends_with('.') && ARITHMETIC.contains(&name)
    })
}

/// Whether `text` begins with a call to one of [`ARITHMETIC`]'s methods.
fn calls_arithmetic(text: &str) -> bool {
    text.strip_prefix('.').is_some_and(|call| {
        let name_len = call.bytes().take_while(|&b| is_ident_byte(b)).count();
        ARITHMETIC.contains(&&call[..name_len]) && call[name_len..].starts_with('(')
    })
}

/// Whether the literal is the whole value bound, assigned or given a field.
fn whole_value(before: &str, after: &str) -> bool {
    let ends = after.is_empty() || after.starts_with([';', ',', '}']);
    let assigned = before.strip_suffix('=').is_some_and(|left| {
        !left.ends_with([
            '=', '!', '<', '>', '+', '-', '*', '/', '%', '&', '|', '^', '.',
        ])
    });
    let field = before.strip_suffix(':').is_some_and(|left| {
        !left.ends_with(':')
            && left
                .trim_end()
                .bytes()
                .next_back()
                .is_some_and(is_ident_byte)
    });
    ends && (assigned || field)
}

/// Whether `code[start..end]` is an element of a tuple, an array or a match
/// arm written on the line.
fn element(code: &str, start: usize, end: usize) -> bool {
    let before = code[..start].trim_end();
    let after = code[end..].trim_start();
    if before.ends_with("=>") {
        return after.is_empty() || after.starts_with([',', '}']);
    }
    let Some(open) = enclosing(&code[..start]) else {
        return false;
    };
    let ahead = code[..open].trim_end().bytes().next_back();
    let comma = before.ends_with(',') || after.starts_with(',');
    let (listed, closer) = match code.as_bytes()[open] {
        b'[' => (
            !ahead.is_some_and(|b| is_ident_byte(b) || matches!(b, b')' | b']')),
            ']',
        ),
        // Brackets with no comma group an expression rather than list one.
        _ => (
            comma
                && !ahead
                    .is_some_and(|b| is_ident_byte(b) || matches!(b, b'!' | b'>' | b')' | b']')),
            ')',
        ),
    };
    listed
        && (before.ends_with(',') || before.len() == open + 1)
        && (after.starts_with(',') || after.starts_with(closer))
}

/// The byte offset of the bracket `before` leaves open innermost, if any.
fn enclosing(before: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, b) in before.bytes().enumerate().rev() {
        match b {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' if depth > 0 => depth -= 1,
            b'(' | b'[' => return Some(at),
            b'{' => return None,
            _ => {}
        }
    }
    None
}

/// Whether `code` raises ten to the ninth or a thousand to the third, the
/// billion respelled.
fn powers(code: &str) -> bool {
    [".pow(", ".powi(", ".powf("].iter().any(|call| {
        code.match_indices(call).any(|(at, method)| {
            let bytes = code.as_bytes();
            let receiver_len = bytes[..at]
                .iter()
                .rev()
                .take_while(|&&b| is_ident_byte(b) || b == b'.')
                .count();
            let receiver = &code[at - receiver_len..at];
            if !receiver.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                return false;
            }
            let argument = &code[at + method.len()..];
            let argument = &argument[..argument.find(')').unwrap_or(argument.len())];
            (worth(receiver, "1", 1) && worth(argument, "9", 0))
                || (worth(receiver, "1", 3) && worth(argument, "3", 0))
        })
    })
}

/// Whether `code` declares either shared name anew.
fn copies(code: &str) -> bool {
    binding(code).is_some_and(|name| ["NANOS_PER_SEC", "NANOS_PER_SEC_U64"].contains(&name))
}

/// Whether `code` derives the `u64` twin from the `u32` again, as a cast or a
/// `u64::from`, by any path to it.
fn rederives(code: &str) -> bool {
    code.match_indices("NANOS_PER_SEC").any(|(at, word)| {
        let end = at + word.len();
        if code.as_bytes().get(end).copied().is_some_and(is_ident_byte) {
            return false;
        }
        let Some(start) = path_start(code, at) else {
            return false;
        };
        let after = code[end..].trim_start();
        let cast = after
            .strip_prefix("as")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .and_then(|rest| rest.trim_start().strip_prefix("u64"))
            .is_some_and(|tail| !tail.bytes().next().is_some_and(is_ident_byte));
        let from = after.starts_with(')')
            && code[..start]
                .trim_end()
                .strip_suffix('(')
                .and_then(|call| call.trim_end().strip_suffix("u64::from"))
                .is_some_and(|before| !before.bytes().next_back().is_some_and(is_ident_byte));
        cast || from
    })
}

/// Where the path whose last segment begins at `at` begins, or `None` where
/// that segment is the tail of a longer identifier.
fn path_start(code: &str, mut at: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    loop {
        match at.checked_sub(1).map(|k| bytes[k]) {
            Some(b) if is_ident_byte(b) => return None,
            Some(b':') if at >= 2 && bytes[at - 2] == b':' => {
                let segment_end = at - 2;
                let segment_start = bytes[..segment_end]
                    .iter()
                    .rposition(|&b| !is_ident_byte(b))
                    .map_or(0, |k| k + 1);
                if segment_start == segment_end {
                    return Some(segment_end);
                }
                at = segment_start;
            }
            _ => return Some(at),
        }
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The name a `const`, `static` or `let` on `code` binds, empty for a pattern.
fn binding(code: &str) -> Option<&str> {
    let mut rest = code.trim_start();
    if let Some(after) = rest.strip_prefix("pub") {
        rest = match after.trim_start().strip_prefix('(') {
            Some(scoped) => scoped.split_once(')')?.1,
            None => after,
        }
        .trim_start();
    }
    let rest = ["const ", "static mut ", "static ", "let mut ", "let "]
        .iter()
        .find_map(|keyword| rest.strip_prefix(keyword))?;
    let name_len = rest.bytes().take_while(|&b| is_ident_byte(b)).count();
    Some(&rest[..name_len])
}

/// Run the check, failing with every conversion by the bare number and every
/// copy of the constant.
pub fn run(root: &Path, children: &Children) -> Result<(), String> {
    source_tree::refuse(
        "nanos-check: name nanoseconds per second as tairix_abi::time::NANOS_PER_SEC_U64, or \
         NANOS_PER_SEC for a u32 and a wider type's conversion, rather than spelling the number, \
         deriving the u64 twin again or declaring either name anew; a billion that is no \
         conversion is listed, with its reason, in the check's exemptions:",
        &scan(root, children)?,
    )
}

#[cfg(test)]
mod tests {
    use super::{excuse, scan, scan_source, Exemption, EXEMPT};
    use crate::children::Children;
    use crate::commands::source_tree::Finding;

    #[test]
    fn the_workspace_names_nanoseconds_per_second_everywhere() {
        let mut root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        root.pop();
        root.pop();
        let found = scan(&root, &Children::default()).expect("scan");
        assert!(found.is_empty(), "spelled: {found:#?}");
    }

    fn found(source: &str) -> usize {
        let mut out = Vec::new();
        scan_source("a.rs", source, &mut out);
        out.len()
    }

    #[test]
    fn every_conversion_by_the_bare_number_is_found() {
        for source in [
            "let secs = ns / 1_000_000_000;",
            "let ns = secs * 1_000_000_000;",
            "let ns = 1_000_000_000 * secs;",
            "let sub = ns % 1_000_000_000;",
            "    / 1_000_000_000",
            "x *= 1_000_000_000;",
            "let ns = u128::from(t).saturating_mul(1_000_000_000);",
            "let ns = t.checked_mul(1_000_000_000u64)?;",
            "let s = total.div_euclid(1_000_000_000);",
            "1_000_000_000_u64.saturating_mul(secs)",
            "let q = (a * 1000000000) / b;",
            "let q = n * 1_000_000_000i128;",
            "let ns = x * (1_000_000_000);",
            "let ns = 1_000_000_000 as u64 * x;",
            "let ns = u64::from(1_000_000_000u32) * x;",
            "let ns = x * core::primitive::u64::from(1_000_000_000_u32);",
            "let ns = x * u64::try_from(1_000_000_000_i64)?;",
            "let up = ns.next_multiple_of(1_000_000_000);",
            "let whole = ns.is_multiple_of(1_000_000_000);",
            "let (q, _) = ns.overflowing_div(1_000_000_000);",
            "let r = ns.wrapping_rem_euclid(1_000_000_000);",
            "let ns = s.strict_mul(1_000_000_000);",
            "let carry = 1_000_000_000 - nanos;",
            "let later = now + 1_000_000_000;",
            "let jitter = i64::from(draw) - 1_000_000_000;",
            "let later = now.saturating_add(1_000_000_000);",
            "t -= 1_000_000_000;",
            "let secs = ns as f64 / 1e9;",
            "let ns = secs * 1_000_000_000.0;",
            "let ns = (s * 1e9) as u64;",
            "let s = ns as f32 / 1.0e9_f32;",
            "let s = ns as f64 / 1E+9;",
            "let s = ns as f64 / 10e8;",
            "let ns = s * 0.1e10;",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    #[test]
    fn a_conversion_rustfmt_wrapped_is_found() {
        for source in [
            "let ns = 1_000_000_000_u64\n    .saturating_mul(secs);",
            "let ns = secs\n    * 1_000_000_000;",
            "let ns = later\n    - 1_000_000_000;",
            "let ns = earlier\n    + 1_000_000_000;",
            "let ns = secs *\n    1_000_000_000;",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    /// A bracket the literal sits in parts it from the line before.
    #[test]
    fn a_bracketed_literal_takes_no_operator_from_the_line_before() {
        assert_eq!(found("let t = a *\n    (1_000_000_000).max(b);"), 0);
    }

    /// The lexer that blanks literals carries a comment or a string across
    /// lines, so neither reads as code.
    #[test]
    fn a_billion_in_a_comment_or_a_string_across_lines_is_left_alone() {
        for source in [
            "/*\n let ns = s * 1_000_000_000;\n*/",
            "let s = r#\"\n 1_000_000_000 * x\n\"#;",
            "let c = '\\u{1e9}'; let x = y * 2;",
        ] {
            assert_eq!(found(source), 0, "{source}");
        }
    }

    #[test]
    fn every_whole_value_is_found() {
        for source in [
            "const SECOND: u64 = 1_000_000_000;",
            "    pub(crate) const ONE_SEC_NANOS: u128 = 1_000_000_000;",
            "pub const NANOS_PER_SECOND: u64 = 1_000_000_000;",
            "static S: u64 = 1_000_000_000;",
            "let second = 1_000_000_000;",
            "let mut ns: u64 = 1_000_000_000;",
            "let wide = u128::from(1_000_000_000_u64);",
            "    window_ns: 1_000_000_000,",
            "    until_ns: 1_000_000_000",
            "let p = Profile { wait_ns: 1_000_000_000, tries: 3 };",
            "args.0[1] = 1_000_000_000;",
            "fw.arm.hz = 1_000_000_000;",
            "const STRETCH_NS: u64 =\n    1_000_000_000;",
            "const NANOS_PER_SEC: u128 = tairix_abi::time::NANOS_PER_SEC as u128;",
            "pub(crate) const NANOS_PER_SEC_U64: u64 = 1_000_000_000;",
            "static NANOS_PER_SEC_U64: u64 = tairix_abi::time::NANOS_PER_SEC_U64;",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    #[test]
    fn every_element_of_a_table_is_found() {
        for source in [
            "    (n, 1_000_000_000)",
            "const SCALES: [u64; 3] = [1, 1_000, 1_000_000_000];",
            "let steps = vec![1_000_000_000, 5];",
            "    \"s\" => 1_000_000_000,",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    #[test]
    fn every_power_of_ten_worth_a_billion_is_found() {
        for source in [
            "const SECOND: u64 = 10_u64.pow(9);",
            "let secs = elapsed_ns / 10u64.pow(9);",
            "let scale = 1000_i64.pow(3);",
            "let s = ns as f64 / 10.0_f64.powi(9);",
            "let s = ns as f64 / 10.0_f64.powf(9.0);",
            "f(1_000_u128.pow(3))",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    #[test]
    fn every_derivation_of_the_twin_is_found() {
        for source in [
            "let ns = secs * u64::from(NANOS_PER_SEC);",
            "let ns = secs.checked_mul(u64::from( tairix_abi::time::NANOS_PER_SEC ))?;",
            "pub const WAIT_NS: u64 = 5 * tairix_abi::time::NANOS_PER_SEC as u64;",
            "const SECOND: u64 = NANOS_PER_SEC as u64;",
            "let ns = (frac * NANOS_PER_SEC as u64) >> 32;",
            "let ns = f(::tairix_abi::time::NANOS_PER_SEC as  u64);",
        ] {
            assert_eq!(found(source), 1, "{source}");
        }
    }

    #[test]
    fn a_value_a_comment_or_a_string_is_left_alone() {
        for source in [
            "let at = Time64::from_secs(1_000_000_000);",
            "let at = Time64::from_secs(-1_000_000_000);",
            "return -1_000_000_000;",
            "let back = if early { -1_000_000_000 } else { 0 };",
            "frequency_hz(3, 1, 1_000_000_000)",
            "assert_eq!(ns, 1_000_000_000);",
            "let hz = f(1_000_000_000) * 2;",
            "record_with(1, b, 1_000_000_000, 0)",
            "// ns / 1_000_000_000 is the whole seconds",
            "/// `ticks * 1_000_000_000 / hz`",
            "let s = \"1_000_000_000 * x\";",
            "let x = 10_000_000_000 / 3;",
            "let big = 11_000_000_000 * x;",
            "let id = 0x1_000_000_000 * x;",
            "let x = 1e10 / rate;",
            "let x = 999_999_999.999_999_999 * rate;",
            "const SECOND: u64 = NANOS_PER_SEC_U64;",
            "let per = NANOS_PER_SEC_U64;",
            "const ANNOUNCE_INTERVAL: u128 = NANOS_PER_SEC as u128;",
            "let wide = u128::from(tairix_abi::time::NANOS_PER_SEC) * n;",
            "let signed = i64::from(NANOS_PER_SEC);",
            "let index = NANOS_PER_SEC as usize;",
            "let other = MY_NANOS_PER_SEC as u64;",
            "let other = u64::from(NANOS_PER_SEC_TICKS);",
            "let other = xu64::from(NANOS_PER_SEC);",
            "let other = NANOS_PER_SEC as u64x;",
            "if a == 1_000_000_000 { }",
            "if nanos >= 1_000_000_000 {",
            "for ns in 0..1_000_000_000 {",
            "let span = 0..=1_000_000_000;",
            "let hz = f(/* ns */ 1_000_000_000);",
            "let cell = table[1_000_000_000];",
            "let nanos = tairix_abi::time::NANOS_PER_SEC - 1;",
            "let c = '\"'; let d = f(1_000_000_000);",
            "let big = 10_u64.pow(8);",
            "const MOST: f64 = 1e9;",
            "    x: 1.0e9,",
            "let span = (1e-6, 1e9);",
            "let sq = x.pow(9);",
            "let gib = 2_u64.pow(30);",
            "let next = 1_000_000_000.max(x);",
        ] {
            assert_eq!(found(source), 0, "{source}");
        }
    }

    #[test]
    fn the_definitions_alone_may_spell_the_number() {
        let mut out = Vec::new();
        scan_source(
            "lib/abi/src/time.rs",
            "pub const NANOS_PER_SEC: u32 = 1_000_000_000;\n\
             pub const NANOS_PER_SEC_U64: u64 = NANOS_PER_SEC as u64;\n\
             let per = 1_000_000_000 * 2;\n",
            &mut out,
        );
        let lines: Vec<usize> = out.iter().map(|finding| finding.line).collect();
        assert_eq!(lines, [3]);
    }

    /// An exempt line is kept, and an exemption no line reads any more is a
    /// finding of its own, so the list can only shrink.
    #[test]
    fn an_exemption_keeps_its_line_and_a_stale_one_is_refused() {
        let line = |path: &str, text: &str| Finding {
            path: path.to_string(),
            line: 7,
            text: text.to_string(),
        };
        let exempt = [
            Exemption {
                file: "a.rs",
                line: "const HZ: u64 = 1_000_000_000;",
                reason: "a gigahertz rate",
            },
            Exemption {
                file: "b.rs",
                line: "const GONE: u64 = 1_000_000_000;",
                reason: "fixed since",
            },
        ];
        let left = excuse(
            vec![
                line("a.rs", "const HZ: u64 = 1_000_000_000;"),
                line("a.rs", "let ns = s * 1_000_000_000;"),
            ],
            &exempt,
        );
        let paths: Vec<(&str, usize)> = left.iter().map(|f| (f.path.as_str(), f.line)).collect();
        assert_eq!(paths, [("a.rs", 7), ("b.rs", 0)]);
    }

    /// An entry keeps one line: a second copy of it is a finding.
    #[test]
    fn an_exemption_keeps_one_line_and_not_its_copy() {
        let copy = || Finding {
            path: "a.rs".to_string(),
            line: 3,
            text: "const HZ: u64 = 1_000_000_000;".to_string(),
        };
        let exempt = [Exemption {
            file: "a.rs",
            line: "const HZ: u64 = 1_000_000_000;",
            reason: "a gigahertz rate",
        }];
        assert_eq!(excuse(vec![copy(), copy()], &exempt), [copy()]);
    }

    #[test]
    fn every_exemption_says_why() {
        for entry in EXEMPT {
            assert!(
                !entry.reason.trim().is_empty(),
                "{}: {}",
                entry.file,
                entry.line
            );
        }
    }
}
