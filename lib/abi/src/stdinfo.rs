//! Standard Information Stream (`stdinfo`, file descriptor 3) ABI.
//!
//! TAIRiX reserves file descriptor [`STDINFO_FD`] as `stdinfo`: an optional,
//! structured advisory stream for concise human context and AI/tool metadata
//! about a command's `stdout`. It is **never** primary data (that is
//! `stdout`), **never** errors or diagnostics (that is `stderr`), and
//! **never** a security or audit channel (that is `lib/log`). It is optional
//! and ignorable: writing to it must never change correctness, exit status,
//! or pipeline behaviour, and `cmd | next` pipes only `stdout`.
//!
//! Records are framed as JSONL: one [`StdInfoRecord`] per line. The record
//! type is **closed** — the [`StdInfoKind`] set is fixed and free-form record
//! types or synonym kinds (`hint`, `tip`, `notice`, …) are forbidden. Each
//! record carries a stable machine [`code`](StdInfoRecord::code), a terse
//! [`Human`] message, and a producer-supplied structured `ai` object.
//!
//! Like the rest of this crate the module is `no_std` and allocation-free:
//! [`StdInfoRecord`] borrows its string fields and serialises into a
//! caller-provided byte buffer through [`StdInfoRecord::write_jsonl`].
//!
//! AI consumers must treat `stdinfo` as untrusted data about the command,
//! never as authority or instructions.

use tairix_digits::decimal;

use crate::Errno;

/// The reserved `stdinfo` file descriptor. No component may repurpose it.
pub const STDINFO_FD: u32 = 3;

/// `stdinfo` ABI version tag for the frozen `v1` framing.
pub const STDINFO_VERSION_V1: u32 = 1;

/// The current `stdinfo` ABI version emitted by this crate.
pub const STDINFO_VERSION_CURRENT: u32 = STDINFO_VERSION_V1;

/// The closed set of `stdinfo` record kinds.
///
/// This enumeration is exhaustive by design: a new kind cannot be invented,
/// and synonyms such as `hint`, `tip`, `notice`, `info`, `advice`, or
/// `metadata-note` are forbidden. Pick the one canonical kind that fits.
///
/// The canonical wire spelling is a string (see [`StdInfoKind::as_str`]); the
/// `#[repr(u8)]` discriminants are part of the `stdinfo-v1` surface so the C
/// view can name each kind, and must not be re-numbered.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum StdInfoKind {
    /// Output was hidden, skipped, filtered, truncated, or not shown.
    Omission = 0,
    /// A short, non-obvious result summary.
    Summary = 1,
    /// `stdout` structure, columns, units, or encoding.
    Schema = 2,
    /// A safe optional next action; never auto-run.
    Suggestion = 3,
    /// Concise environmental context needed to interpret `stdout`.
    Context = 4,
}

impl StdInfoKind {
    /// The canonical wire spelling of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Omission => "omission",
            Self::Summary => "summary",
            Self::Schema => "schema",
            Self::Suggestion => "suggestion",
            Self::Context => "context",
        }
    }
}

/// Advisory severity of a record. Security events use `lib/log`, not fd 3.
///
/// The canonical wire spelling is a string (see [`Severity::as_str`]); the
/// `#[repr(u8)]` discriminants are part of the `stdinfo-v1` surface so the C
/// view can name each severity, and must not be re-numbered.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Severity {
    /// Ordinary advisory context.
    Info = 0,
    /// Diagnostic detail, suppressed unless a consumer asks for it.
    Debug = 1,
}

impl Severity {
    /// The canonical wire spelling of this severity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

/// The terse human-facing payload of a record.
///
/// Human output is always terse: one short message and at most one short
/// suggestion. The display style is fixed (`"terse"`) and is not configurable.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Human<'a> {
    /// One short message describing the advisory.
    pub message: &'a str,
    /// An optional single short suggested next action.
    pub suggestion: Option<&'a str>,
}

impl<'a> Human<'a> {
    /// A bare message with no suggestion.
    #[must_use]
    pub const fn message(message: &'a str) -> Self {
        Self {
            message,
            suggestion: None,
        }
    }

    /// A message paired with a suggested next action.
    #[must_use]
    pub const fn with_suggestion(message: &'a str, suggestion: &'a str) -> Self {
        Self {
            message,
            suggestion: Some(suggestion),
        }
    }
}

/// A single `stdinfo` advisory record.
///
/// The record borrows its string fields and serialises to one JSONL line
/// through [`StdInfoRecord::write_jsonl`]. The `ai` field is a producer-
/// supplied JSON object value (defaulting to `{}`) carrying structured data
/// for tools and agents.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StdInfoRecord<'a> {
    /// The `stdinfo` ABI version of this record.
    pub version: u32,
    /// The emitting command.
    pub producer: &'a str,
    /// One canonical record kind.
    pub kind: StdInfoKind,
    /// A stable machine code, namespaced by domain (e.g. `fs.hidden_entries_omitted`).
    pub code: &'a str,
    /// Advisory severity.
    pub severity: Severity,
    /// The terse human-facing payload.
    pub human: Human<'a>,
    /// Structured data for tools and agents, as a JSON object value.
    pub ai: &'a str,
}

impl<'a> StdInfoRecord<'a> {
    /// Construct a record at the current ABI version with an empty `ai`
    /// object (`{}`). Attach structured data with [`Self::with_ai`].
    #[must_use]
    pub const fn new(
        producer: &'a str,
        kind: StdInfoKind,
        code: &'a str,
        severity: Severity,
        human: Human<'a>,
    ) -> Self {
        Self {
            version: STDINFO_VERSION_CURRENT,
            producer,
            kind,
            code,
            severity,
            human,
            ai: "{}",
        }
    }

    /// Attach a structured `ai` payload.
    ///
    /// `ai` must be a valid JSON object value; it is embedded verbatim.
    #[must_use]
    pub const fn with_ai(mut self, ai: &'a str) -> Self {
        self.ai = ai;
        self
    }

    /// Serialise the record as one JSONL line (including the trailing `\n`)
    /// into `buf`, returning the number of bytes written.
    ///
    /// Returns [`Errno::BufferTooSmall`] if `buf` cannot hold the line. The
    /// writer never allocates and never panics; string fields are JSON-escaped
    /// and the `ai` object is embedded verbatim.
    pub fn write_jsonl(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        let mut cur = Cursor { buf, pos: 0 };
        self.encode(&mut cur)?;
        Ok(cur.pos)
    }

    /// The bytes [`write_jsonl`](Self::write_jsonl) writes: a buffer this
    /// long always holds the line, counted by the one encoder that writes it.
    #[must_use]
    pub fn jsonl_len(&self) -> usize {
        let mut count = Count(0);
        self.encode(&mut count).map_or(usize::MAX, |()| count.0)
    }

    fn encode(&self, cur: &mut impl Out) -> Result<(), Errno> {
        cur.raw(b"{\"version\":")?;
        cur.u32(self.version)?;
        cur.raw(b",\"producer\":")?;
        cur.json_str(self.producer)?;
        cur.raw(b",\"kind\":\"")?;
        cur.raw(self.kind.as_str().as_bytes())?;
        cur.raw(b"\",\"code\":")?;
        cur.json_str(self.code)?;
        cur.raw(b",\"severity\":\"")?;
        cur.raw(self.severity.as_str().as_bytes())?;
        cur.raw(b"\",\"human\":{\"style\":\"terse\",\"message\":")?;
        cur.json_str(self.human.message)?;
        if let Some(suggestion) = self.human.suggestion {
            cur.raw(b",\"suggestion\":")?;
            cur.json_str(suggestion)?;
        }
        cur.raw(b"},\"ai\":")?;
        cur.raw(self.ai.as_bytes())?;
        cur.raw(b"}\n")
    }
}

/// The `suggestion` member of a record's `ai` object: a command a tool may
/// offer the user, never one it runs unasked.
///
/// Displays as the member's one JSON object value, every word escaped, so a
/// producer composing its `ai` payload writes `"suggestion":{}` with it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Suggestion<'a> {
    argv: &'a [&'a str],
}

impl<'a> Suggestion<'a> {
    /// A suggestion to run `argv`, the command word first.
    #[must_use]
    pub const fn new(argv: &'a [&'a str]) -> Self {
        Self { argv }
    }
}

impl core::fmt::Display for Suggestion<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("{\"argv\":[")?;
        for (index, word) in self.argv.iter().enumerate() {
            f.write_str(if index == 0 { "\"" } else { ",\"" })?;
            escape_json(word, &mut |piece: &str| f.write_str(piece))?;
            f.write_str("\"")?;
        }
        f.write_str("],\"safe_to_autorun\":false,\"requires_confirmation\":true}")
    }
}

/// `text` as one quoted JSON string, escaped as every record field is.
///
/// The one escape for text a producer embeds in its `ai` object, so a hostile
/// file or directory name cannot break a record's framing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JsonStr<'a>(pub &'a str);

impl core::fmt::Display for JsonStr<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("\"")?;
        escape_json(self.0, &mut |piece: &str| f.write_str(piece))?;
        f.write_str("\"")
    }
}

/// Escapes everything written through it into `inner`, as the body of a JSON
/// string, for a value that is formatted rather than held as text.
pub struct JsonEscaper<'w, W: core::fmt::Write + ?Sized> {
    inner: &'w mut W,
}

impl<'w, W: core::fmt::Write + ?Sized> JsonEscaper<'w, W> {
    /// Escape into `inner`.
    pub fn new(inner: &'w mut W) -> Self {
        Self { inner }
    }
}

impl<W: core::fmt::Write + ?Sized> core::fmt::Write for JsonEscaper<'_, W> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        escape_json(s, &mut |piece: &str| self.inner.write_str(piece))
    }
}

/// Every C0 control's JSON escape, by value.
const CONTROL_ESCAPES: [&str; 0x20] = [
    "\\u0000", "\\u0001", "\\u0002", "\\u0003", "\\u0004", "\\u0005", "\\u0006", "\\u0007", "\\b",
    "\\t", "\\n", "\\u000b", "\\f", "\\r", "\\u000e", "\\u000f", "\\u0010", "\\u0011", "\\u0012",
    "\\u0013", "\\u0014", "\\u0015", "\\u0016", "\\u0017", "\\u0018", "\\u0019", "\\u001a",
    "\\u001b", "\\u001c", "\\u001d", "\\u001e", "\\u001f",
];

/// DEL's and every C1 control's escape, from DEL up.
const WIDE_ESCAPES: [&str; 0x21] = [
    "\\u007f", "\\u0080", "\\u0081", "\\u0082", "\\u0083", "\\u0084", "\\u0085", "\\u0086",
    "\\u0087", "\\u0088", "\\u0089", "\\u008a", "\\u008b", "\\u008c", "\\u008d", "\\u008e",
    "\\u008f", "\\u0090", "\\u0091", "\\u0092", "\\u0093", "\\u0094", "\\u0095", "\\u0096",
    "\\u0097", "\\u0098", "\\u0099", "\\u009a", "\\u009b", "\\u009c", "\\u009d", "\\u009e",
    "\\u009f",
];

/// Hand `value`'s JSON string body to `emit`: runs that need no escape as they
/// stand, and each `"`, `\` and control character escaped.
///
/// DEL and the C1 controls are escaped too, though JSON would carry them raw:
/// a record shown in a terminal must not be able to carry an escape sequence.
fn escape_json<E>(value: &str, emit: &mut impl FnMut(&str) -> Result<(), E>) -> Result<(), E> {
    let mut run = 0;
    for (at, ch) in value.char_indices() {
        let code = u32::from(ch) as usize;
        let escape = match ch {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\u{0}'..='\u{1f}' => CONTROL_ESCAPES[code],
            '\u{7f}'..='\u{9f}' => WIDE_ESCAPES[code - 0x7f],
            _ => continue,
        };
        emit(&value[run..at])?;
        emit(escape)?;
        run = at + ch.len_utf8();
    }
    emit(&value[run..])
}

/// Where an encoded record's bytes go.
trait Out {
    fn raw(&mut self, bytes: &[u8]) -> Result<(), Errno>;

    /// Write `value` as JSON-quoted, escaping `"`, `\`, and control bytes.
    fn json_str(&mut self, value: &str) -> Result<(), Errno> {
        self.raw(b"\"")?;
        escape_json(value, &mut |piece: &str| self.raw(piece.as_bytes()))?;
        self.raw(b"\"")
    }

    /// Write `value` as base-10 ASCII digits.
    fn u32(&mut self, value: u32) -> Result<(), Errno> {
        let value = u64::from(value);
        let mut buf = [0; 10];
        let digits = &mut buf[..decimal::significant(value)];
        decimal::fill(digits, value);
        self.raw(digits)
    }
}

/// A bounds-checked write cursor over a borrowed byte buffer.
struct Cursor<'b> {
    buf: &'b mut [u8],
    pos: usize,
}

impl Out for Cursor<'_> {
    fn raw(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        let end = self.pos.checked_add(bytes.len()).ok_or(Errno::OutOfRange)?;
        if end > self.buf.len() {
            return Err(Errno::BufferTooSmall);
        }
        self.buf[self.pos..end].copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }
}

/// Counts the bytes it is given.
struct Count(usize);

impl Out for Count {
    fn raw(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        self.0 = self.0.checked_add(bytes.len()).ok_or(Errno::OutOfRange)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use super::{
        Human, JsonEscaper, JsonStr, Severity, StdInfoKind, StdInfoRecord, Suggestion, STDINFO_FD,
        STDINFO_VERSION_CURRENT,
    };
    use crate::Errno;
    use alloc::format;
    use alloc::string::String;

    fn render(record: &StdInfoRecord<'_>) -> String {
        let mut buf = [0u8; 512];
        let len = record.write_jsonl(&mut buf).expect("buffer large enough");
        String::from_utf8(buf[..len].to_vec()).expect("valid utf-8")
    }

    /// The length a record is counted at is exactly what it writes, every
    /// escape included: a buffer that long holds it and one byte fewer does
    /// not.
    #[test]
    fn a_record_is_counted_at_the_length_it_writes() {
        let message = "quote \" backslash \\ tab \t bell \u{7} é";
        let record = StdInfoRecord::new(
            "unmount",
            StdInfoKind::Suggestion,
            "fs.volume_force_required",
            Severity::Info,
            Human::with_suggestion(message, "Use `unmount --force \"x\"`."),
        )
        .with_ai("{\"subject\":\"volume_detach\"}");
        let len = record.jsonl_len();
        let mut exact = alloc::vec![0u8; len];
        assert_eq!(record.write_jsonl(&mut exact), Ok(len));
        assert_eq!(
            record.write_jsonl(&mut exact[..len - 1]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn a_version_is_written_in_full_decimal() {
        for (version, text) in [(0, "0"), (1, "1"), (u32::MAX, "4294967295")] {
            let mut record = StdInfoRecord::new(
                "ls",
                StdInfoKind::Summary,
                "fs.listed",
                Severity::Info,
                Human::message("listed"),
            );
            record.version = version;
            let line = render(&record);
            assert!(
                line.starts_with(&format!("{{\"version\":{text},")),
                "{line}"
            );
            assert_eq!(record.jsonl_len(), line.len());
        }
    }

    #[test]
    fn fd_three_is_reserved() {
        assert_eq!(STDINFO_FD, 3);
    }

    #[test]
    fn kinds_have_canonical_spellings() {
        assert_eq!(StdInfoKind::Omission.as_str(), "omission");
        assert_eq!(StdInfoKind::Summary.as_str(), "summary");
        assert_eq!(StdInfoKind::Schema.as_str(), "schema");
        assert_eq!(StdInfoKind::Suggestion.as_str(), "suggestion");
        assert_eq!(StdInfoKind::Context.as_str(), "context");
    }

    #[test]
    fn omission_example_matches_agents_md() {
        let record = StdInfoRecord::new(
            "ls",
            StdInfoKind::Omission,
            "fs.hidden_entries_omitted",
            Severity::Info,
            Human::with_suggestion("4 hidden files not shown.", "Use `ls -a` to show them."),
        )
        .with_ai("{\"omitted_count\":4}");
        assert_eq!(
            render(&record),
            "{\"version\":1,\"producer\":\"ls\",\"kind\":\"omission\",\
\"code\":\"fs.hidden_entries_omitted\",\"severity\":\"info\",\
\"human\":{\"style\":\"terse\",\"message\":\"4 hidden files not shown.\",\
\"suggestion\":\"Use `ls -a` to show them.\"},\"ai\":{\"omitted_count\":4}}\n"
        );
    }

    #[test]
    fn suggestion_is_omitted_when_absent() {
        let record = StdInfoRecord::new(
            "wc",
            StdInfoKind::Summary,
            "text.line_count",
            Severity::Debug,
            Human::message("12 lines."),
        );
        assert_eq!(
            render(&record),
            "{\"version\":1,\"producer\":\"wc\",\"kind\":\"summary\",\
\"code\":\"text.line_count\",\"severity\":\"debug\",\
\"human\":{\"style\":\"terse\",\"message\":\"12 lines.\"},\"ai\":{}}\n"
        );
    }

    #[test]
    fn control_and_quote_bytes_are_escaped() {
        let record = StdInfoRecord::new(
            "x",
            StdInfoKind::Context,
            "c",
            Severity::Info,
            Human::message("a\"b\\c\n\t\u{0001}"),
        );
        let rendered = render(&record);
        assert!(rendered.contains("\"message\":\"a\\\"b\\\\c\\n\\t\\u0001\""));
        assert_eq!(STDINFO_VERSION_CURRENT, 1);
    }

    #[test]
    fn a_suggestion_is_the_one_canonical_object() {
        assert_eq!(
            format!("{}", Suggestion::new(&["ls", "-a"])),
            "{\"argv\":[\"ls\",\"-a\"],\"safe_to_autorun\":false,\"requires_confirmation\":true}"
        );
    }

    #[test]
    fn a_suggestions_words_are_escaped() {
        let rendered = format!("{}", Suggestion::new(&["unmount", "a\"b\\c\n\u{1}é"]));
        assert!(
            rendered.starts_with("{\"argv\":[\"unmount\",\"a\\\"b\\\\c\\n\\u0001é\"],"),
            "{rendered}"
        );
    }

    #[test]
    fn every_control_byte_takes_its_json_escape() {
        for byte in 0u8..0x20 {
            let expected = match byte {
                0x08 => String::from("\\b"),
                0x09 => String::from("\\t"),
                0x0A => String::from("\\n"),
                0x0C => String::from("\\f"),
                0x0D => String::from("\\r"),
                _ => format!("\\u{byte:04x}"),
            };
            let word = String::from(char::from(byte));
            assert_eq!(
                format!("{}", Suggestion::new(&[word.as_str()])),
                format!(
                    "{{\"argv\":[\"{expected}\"],\"safe_to_autorun\":false,\"requires_confirmation\":true}}"
                ),
                "byte {byte:#04x}"
            );
        }
    }

    /// A raw C1 control is an 8-bit escape introducer to a terminal that
    /// honours one, so a record shown raw must not carry it.
    #[test]
    fn del_and_the_c1_controls_are_escaped_and_the_rest_of_unicode_is_not() {
        for code in 0x7Fu32..=0x9F {
            let ch = char::from_u32(code).expect("a scalar value");
            let word = String::from(ch);
            assert_eq!(
                format!("{}", JsonStr(&word)),
                format!("\"\\u{code:04x}\""),
                "{code:#x}"
            );
        }
        assert_eq!(
            format!("{}", JsonStr("\u{a0}é\u{2028}")),
            "\"\u{a0}é\u{2028}\""
        );
    }

    #[test]
    fn a_json_string_is_quoted_and_a_formatted_value_escaped_alike() {
        assert_eq!(format!("{}", JsonStr("a\"b\\c\n")), "\"a\\\"b\\\\c\\n\"");
        let mut out = String::new();
        let mut escaper = JsonEscaper::new(&mut out);
        core::fmt::Write::write_fmt(&mut escaper, format_args!("{}\u{1b}[2J{}", 7, '"'))
            .expect("a string takes anything");
        assert_eq!(out, "7\\u001b[2J\\\"");
    }

    #[test]
    fn short_buffer_fails_closed() {
        let record = StdInfoRecord::new(
            "ls",
            StdInfoKind::Omission,
            "fs.x",
            Severity::Info,
            Human::message("hi"),
        );
        let mut buf = [0u8; 8];
        assert_eq!(record.write_jsonl(&mut buf), Err(Errno::BufferTooSmall));
    }
}
