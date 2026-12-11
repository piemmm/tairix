//! Directory search patterns (MS-FSCC §2.1.4.4): `*` and `?`, and the DOS
//! wildcards `<`, `>` and `"` Windows clients rewrite `*.*`-style patterns
//! into, every comparison ignoring case as a Windows server compares names.
//!
//! A listing's server and the program answering its listings both match
//! through this one definition, so what a pattern selects cannot depend on
//! which of them looked.

use tairix_unicode::{eq_ignoring_case_bmp, simple_upper_bmp};

/// The longest name a pattern is matched against, in characters: what an SMB
/// filename holds.
const MAX_NAME: usize = 255;

/// The longest pattern, in characters.
pub const MAX_PATTERN: usize = 512;

const STAR: char = '*';
const QM: char = '?';
const DOS_STAR: char = '<';
const DOS_QM: char = '>';
const DOS_DOT: char = '"';

/// Whether `pattern` is one a listing may ask with: no separator, stream
/// marker or control character, and no longer than [`MAX_PATTERN`].
#[must_use]
pub fn is_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && pattern.chars().count() <= MAX_PATTERN
        && !pattern
            .chars()
            .any(|c| matches!(c, '\\' | '/' | ':' | '|') || c < ' ')
}

/// Whether `name` is one `pattern` selects.
#[must_use]
pub fn matches(pattern: &str, name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains([STAR, QM, DOS_STAR, DOS_QM, DOS_DOT]) {
        return eq_ignoring_case_bmp(pattern, name);
    }
    let mut chars = ['\0'; MAX_NAME];
    let mut len = 0;
    for c in name.chars() {
        let Some(slot) = chars.get_mut(len) else {
            return false;
        };
        *slot = simple_upper_bmp(c);
        len += 1;
    }
    let name = &chars[..len];
    let last_dot = name.iter().rposition(|&c| c == '.');
    // `row[j]`: whether the pattern from the current position matches the
    // name from `j`, built from the pattern's end towards its start.
    let mut next = [false; MAX_NAME + 1];
    let mut row = [false; MAX_NAME + 1];
    next[len] = true;
    let mut upper = tairix_inline::ArrayVec::<char, MAX_PATTERN>::new();
    for c in pattern.chars() {
        if upper.try_push(simple_upper_bmp(c)).is_err() {
            return false;
        }
    }
    for &p in upper.iter().rev() {
        for j in (0..=len).rev() {
            let at = name.get(j).copied();
            row[j] = match p {
                STAR => next[j] || (at.is_some() && row[j + 1]),
                QM => at.is_some() && next[j + 1],
                DOS_STAR => {
                    // Anything up to, but never across, the name's last dot.
                    next[j] || (at.is_some() && Some(j) != last_dot && row[j + 1])
                }
                DOS_QM => match at {
                    // At a dot or the end it matches nothing.
                    None | Some('.') => next[j],
                    Some(_) => next[j + 1],
                },
                DOS_DOT => match at {
                    Some('.') => next[j + 1],
                    None => next[j],
                    Some(_) => false,
                },
                literal => at == Some(literal) && next[j + 1],
            };
        }
        core::mem::swap(&mut next, &mut row);
    }
    next[0]
}

#[cfg(test)]
mod tests {
    use super::{is_pattern, matches};

    #[test]
    fn star_and_question_mark_match_as_everywhere() {
        for (pattern, name, expected) in [
            ("*", "anything.txt", true),
            ("*.txt", "notes.txt", true),
            ("*.txt", "notes.txt.bak", false),
            ("*.TXT", "notes.txt", true),
            ("n?tes.txt", "notes.txt", true),
            ("n?tes.txt", "nates.txt", true),
            ("n?tes.txt", "ntes.txt", false),
            ("*s*", "notes", true),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbY", false),
            ("Notes.TXT", "notes.txt", true),
            ("notes", "notes.txt", false),
            ("ÉTÉ*", "été.md", true),
        ] {
            assert_eq!(matches(pattern, name), expected, "{pattern:?} {name:?}");
        }
    }

    #[test]
    fn dos_wildcards_match_as_ms_fscc_describes() {
        for (pattern, name, expected) in [
            // `*.*` becomes `<"*`: every name, dotted or not.
            ("<\"*", "readme", true),
            ("<\"*", "readme.txt", true),
            ("<\"*", "a.b.c", true),
            // `<` stops at the last dot, so `<.txt` needs that dot to begin `.txt`.
            ("<.txt", "notes.txt", true),
            ("<.txt", "notes.txt.txt", true),
            ("<.txt", "notes.txt.bak", false),
            // `>` is one character, or nothing at a dot or the end.
            ("ab>>", "ab", true),
            ("ab>>", "abc", true),
            ("ab>>", "abcd", true),
            ("ab>>", "abcde", false),
            ("ab>>.txt", "a.txt", false),
            ("ab>>.txt", "ab.txt", true),
            ("ab>>.txt", "abc.txt", true),
            // `"` is a dot, or nothing past the end.
            ("readme\"", "readme", true),
            ("readme\"", "readme.", true),
            ("readme\"", "readmeX", false),
        ] {
            assert_eq!(matches(pattern, name), expected, "{pattern:?} {name:?}");
        }
    }

    #[test]
    fn a_name_past_any_smb_filename_matches_nothing_but_a_star() {
        let long = "a".repeat(256);
        assert!(!matches("a*", &long));
        assert!(matches("*", &long));
    }

    #[test]
    fn a_pattern_holds_no_separator_stream_or_control_character() {
        for good in ["*", "*.txt", "<\"*", "name"] {
            assert!(is_pattern(good), "{good:?}");
        }
        for bad in ["", "a\\b", "a/b", "file:stream", "a|b", "a\u{1}"] {
            assert!(!is_pattern(bad), "{bad:?}");
        }
        assert!(!is_pattern(&"*".repeat(513)));
        assert!(is_pattern(&"*".repeat(512)));
    }
}
