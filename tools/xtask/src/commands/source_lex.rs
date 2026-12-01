//! The one source lexer the tree scans share: where a line's code, its
//! literals and its comments lie, with what a literal or a block comment
//! carries across lines.

/// The comment and literal spelling of a scanned file type.
///
/// One variant per spelling rather than per extension: an assembler file's
/// spelling is its target's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    /// `//`, nesting `/* … */`, `"…"` and `r#"…"#` strings, `'c'` chars.
    Rust,
    /// The LLVM integrated assembler where `#` opens a comment anywhere, as on
    /// x86-64 and RISC-V; `//` and `/* … */` do too.
    Asm,
    /// AArch64's assembler, whose `#` prefixes an immediate: `//` and
    /// `/* … */` alone.
    Aarch64Asm,
    /// `#` to the end of the line, `'…'`/`"…"` and their triple-quoted forms.
    Toml,
    /// A shell script: `#` at the start of a word; `'…'`, `$'…'` and `"…"`
    /// strings; `\` escapes; here-documents, whose bodies are data.
    Shell,
    /// YAML: `#` after a blank; `'…'` and `"…"` scalars where a scalar starts.
    Yaml,
}

impl Syntax {
    /// The syntax the file at `path` is scanned with, or `None` to skip it.
    /// An assembler file is AArch64's where its path names that target.
    pub(super) fn of(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let (stem, ext) = name.rsplit_once('.')?;
        match ext {
            "rs" => Some(Self::Rust),
            "s" if stem == "aarch64" || path.split('/').any(|part| part == "aarch64") => {
                Some(Self::Aarch64Asm)
            }
            "s" => Some(Self::Asm),
            "toml" => Some(Self::Toml),
            "sh" => Some(Self::Shell),
            "yml" | "yaml" => Some(Self::Yaml),
            _ => None,
        }
    }

    /// Whether `//` opens a comment and `/* … */` a block.
    pub(super) fn slash_comments(self) -> bool {
        matches!(self, Self::Rust | Self::Asm | Self::Aarch64Asm)
    }

    /// Whether a `/*` inside a block comment opens another: Rust's nest, the
    /// assembler's end at the first `*/`.
    fn nests_blocks(self) -> bool {
        self == Self::Rust
    }

    /// Whether a `#` after `prev` opens a comment.
    ///
    /// TOML spells one with `#` outside a string unconditionally, and so does an
    /// assembler whose comment it is. A shell needs it at the start of a word,
    /// after a blank or an operator, so `${#list[@]}` and `"$#"` stay code;
    /// YAML needs a blank before it.
    pub(super) fn hash_comment(self, prev: Option<char>) -> bool {
        match self {
            Self::Rust | Self::Aarch64Asm => false,
            Self::Toml | Self::Asm => true,
            Self::Shell => prev.is_none_or(|prev| prev.is_whitespace() || ";&|()<>".contains(prev)),
            Self::Yaml => prev.is_none_or(char::is_whitespace),
        }
    }

    /// Whether `quote`, at `k`, opens a string rather than a character
    /// constant or an apostrophe in prose.
    ///
    /// Rust and the assembler spell a character constant with single quotes,
    /// so only the double quote opens a string there. A shell opens one with
    /// either quote wherever it stands. YAML opens a quoted scalar only where a
    /// scalar starts, so a plain scalar's `rock 'n roll` is prose. TOML takes
    /// both, and an apostrophe inside a word, which no TOML value spells, is
    /// prose.
    fn opens_string(self, quote: char, chars: &[(usize, char)], k: usize) -> bool {
        let prev = k.checked_sub(1).and_then(|j| at(chars, j));
        match (self, quote) {
            (Self::Yaml, '"' | '\'') => yaml_scalar_starts(chars, k),
            (_, '"') | (Self::Shell, '\'') => true,
            (Self::Toml, '\'') => prev.is_none_or(|prev| !prev.is_alphanumeric()),
            _ => false,
        }
    }

    /// Whether an unterminated quoted literal stays open across the newline.
    ///
    /// A Rust string carries its raw newlines, and so does a shell or YAML
    /// quoted scalar of either quote; the assembler continues one only through
    /// a trailing `\`; TOML forbids a raw newline in either single-line form.
    pub(super) fn string_spans_lines(self, line: &str) -> bool {
        match self {
            Self::Rust | Self::Shell | Self::Yaml => true,
            Self::Asm | Self::Aarch64Asm => line.trim_end().ends_with('\\'),
            Self::Toml => false,
        }
    }
}

/// Where a scan is when it reaches a line boundary: in code, or inside a
/// literal, a block comment or here-documents that carry on across lines.
#[derive(Default, Clone, PartialEq, Eq)]
pub(super) enum Lex {
    #[default]
    Code,
    /// Inside a single-line quoted literal, holding its delimiter.
    Str(char),
    /// Inside a shell `$'…'` literal, which takes `\` escapes.
    Ansi,
    /// Inside a triple-quoted literal, holding its delimiter.
    Triple(char),
    /// Inside an `r#"…"#` literal, holding its hash count.
    Raw(usize),
    /// Inside a `/* … */` comment, holding its nesting depth.
    Block(usize),
    /// Inside the bodies of the shell here-documents a line opened, the one
    /// being read first.
    Heredoc(Vec<HereDoc>),
}

/// A shell here-document a line opened: the word that ends its body, and
/// whether `<<-` strips the body's leading tabs.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct HereDoc {
    delimiter: String,
    strip_tabs: bool,
}

impl HereDoc {
    /// Whether `line` is this document's delimiter line, which ends its body.
    fn ends_at(&self, line: &str) -> bool {
        let line = if self.strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        line == self.delimiter
    }
}

/// What a line holds once lexed.
pub(super) struct Lexed<'a> {
    /// Its code up to any line comment, every literal and block comment in it
    /// blanked character for character, so none reads as code.
    pub(super) code: String,
    /// Its parts of block comments, markers included, in order.
    pub(super) blocks: Vec<&'a str>,
    /// The body of the line comment it ends in, marker included.
    pub(super) comment: Option<&'a str>,
}

/// What a shell line has opened so far that the next character reads: the
/// arithmetic `((` in force, whose `<<` is a shift, and the here-documents
/// whose bodies follow the line.
#[derive(Default)]
struct ShellLine {
    arithmetic: usize,
    documents: Vec<HereDoc>,
}

/// Advance `state` across `line`, answering its code and its comments.
pub(super) fn lex<'a>(line: &'a str, state: &mut Lex, syntax: Syntax) -> Lexed<'a> {
    if let Some(lexed) = here_document_line(line, state) {
        return lexed;
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut code = String::with_capacity(line.len());
    let mut blocks = Vec::new();
    let mut comment = None;
    let mut shell = ShellLine::default();
    // Where the block comment the scan is inside began on this line.
    let mut block_from = matches!(state, Lex::Block(_)).then_some(0);
    let mut k = 0;
    while let Some(&(offset, c)) = chars.get(k) {
        let blanked = if *state == Lex::Code {
            match code_step(&chars, k, state, syntax, &mut shell) {
                Step::Code => {
                    code.push(c);
                    k += 1;
                    continue;
                }
                Step::Blank(len) => {
                    if matches!(state, Lex::Block(_)) {
                        block_from = Some(offset);
                    }
                    len
                }
                Step::Comment => {
                    comment = Some(&line[offset..]);
                    break;
                }
            }
        } else {
            inside_step(&chars, k, state, syntax)
        };
        // A trailing backslash escapes the newline, which is not on this line.
        let blanked = blanked.min(chars.len() - k);
        code.extend(core::iter::repeat_n(' ', blanked));
        k += blanked;
        if *state == Lex::Code {
            if let Some(from) = block_from.take() {
                let to = chars.get(k).map_or(line.len(), |&(at, _)| at);
                blocks.push(&line[from..to]);
            }
        }
    }
    if let Some(from) = block_from {
        blocks.push(&line[from..]);
    }
    if matches!(state, Lex::Str(_)) && !syntax.string_spans_lines(line) {
        *state = Lex::Code;
    }
    if !shell.documents.is_empty() && *state == Lex::Code {
        *state = Lex::Heredoc(shell.documents);
    }
    Lexed {
        code,
        blocks,
        comment,
    }
}

/// A line inside here-document bodies, which is data, ending the first body
/// where it is that body's delimiter line; `None` outside one.
fn here_document_line<'a>(line: &'a str, state: &mut Lex) -> Option<Lexed<'a>> {
    let Lex::Heredoc(documents) = state else {
        return None;
    };
    if documents
        .first()
        .is_some_and(|document| document.ends_at(line))
    {
        documents.remove(0);
    }
    if documents.is_empty() {
        *state = Lex::Code;
    }
    Some(Lexed {
        code: " ".repeat(line.chars().count()),
        blocks: Vec::new(),
        comment: None,
    })
}

/// How many characters from `k` the literal or block comment `state` holds
/// the scan in reads as one, leaving `state` in code where it closes.
fn inside_step(chars: &[(usize, char)], k: usize, state: &mut Lex, syntax: Syntax) -> usize {
    let c = at(chars, k);
    match *state {
        // Only a double-quoted literal takes backslash escapes, and YAML
        // spells a quote inside a single-quoted scalar twice.
        Lex::Str(quote) => match c {
            Some('\\') if quote == '"' => 2,
            Some('\'')
                if quote == '\'' && syntax == Syntax::Yaml && at(chars, k + 1) == Some('\'') =>
            {
                2
            }
            _ if c == Some(quote) => {
                *state = Lex::Code;
                1
            }
            _ => 1,
        },
        Lex::Ansi => match c {
            Some('\\') => 2,
            Some('\'') => {
                *state = Lex::Code;
                1
            }
            _ => 1,
        },
        // TOML's `"""` takes escapes; its `'''` is literal.
        Lex::Triple(quote) => {
            if c == Some('\\') && quote == '"' {
                2
            } else if run(chars, k, quote) >= 3 {
                *state = Lex::Code;
                3
            } else {
                1
            }
        }
        Lex::Raw(hashes) => {
            if c == Some('"') && run(chars, k + 1, '#') >= hashes {
                *state = Lex::Code;
                1 + hashes
            } else {
                1
            }
        }
        Lex::Block(depth) => {
            if c == Some('*') && at(chars, k + 1) == Some('/') {
                *state = if depth == 1 {
                    Lex::Code
                } else {
                    Lex::Block(depth - 1)
                };
                2
            } else if c == Some('/') && at(chars, k + 1) == Some('*') && syntax.nests_blocks() {
                *state = Lex::Block(depth + 1);
                2
            } else {
                1
            }
        }
        // Code is stepped by `code_step`, and here-documents open only at a
        // line's end.
        Lex::Code | Lex::Heredoc(_) => 1,
    }
}

/// What a character of code does.
enum Step {
    /// It stays code.
    Code,
    /// It opens a literal or a block comment, or is a shell operator whose
    /// meaning is taken, spanning this many characters.
    Blank(usize),
    /// It opens the line's comment.
    Comment,
}

/// What the code character at `k` does, entering in `state` any literal or
/// block comment it opens, and in `shell` what a shell line opens.
fn code_step(
    chars: &[(usize, char)],
    k: usize,
    state: &mut Lex,
    syntax: Syntax,
    shell: &mut ShellLine,
) -> Step {
    let prev = k.checked_sub(1).and_then(|j| at(chars, j));
    let next = at(chars, k + 1);
    let c = at(chars, k);
    if syntax == Syntax::Shell {
        if let Some(step) = shell_step(chars, k, state, shell) {
            return step;
        }
    }
    match c {
        Some('/') if syntax.slash_comments() && next == Some('/') => Step::Comment,
        Some('/') if syntax.slash_comments() && next == Some('*') => {
            *state = Lex::Block(1);
            Step::Blank(2)
        }
        Some('#') if syntax.hash_comment(prev) => Step::Comment,
        Some(quote) if syntax.opens_string(quote, chars, k) => {
            if syntax == Syntax::Toml && run(chars, k, quote) >= 3 {
                *state = Lex::Triple(quote);
                Step::Blank(3)
            } else {
                *state = Lex::Str(quote);
                Step::Blank(1)
            }
        }
        Some('r') if syntax == Syntax::Rust => {
            let hashes = run(chars, k + 1, '#');
            if at(chars, k + 1 + hashes) == Some('"') {
                *state = Lex::Raw(hashes);
                Step::Blank(2 + hashes)
            } else {
                Step::Code
            }
        }
        // A character constant cannot open a string, so its body is no code:
        // a quote between the ticks must not read as one.
        Some('\'') if matches!(syntax, Syntax::Rust | Syntax::Asm | Syntax::Aarch64Asm) => {
            char_literal(chars, k).map_or(Step::Code, Step::Blank)
        }
        _ => Step::Code,
    }
}

/// What a shell's own spelling makes of the code character at `k`, or `None`
/// where it reads as in any syntax: a `\` escapes the character after it,
/// `$'` opens a literal that takes escapes, `((` and `))` open and close
/// arithmetic, and `<<` outside arithmetic opens a here-document.
fn shell_step(
    chars: &[(usize, char)],
    k: usize,
    state: &mut Lex,
    shell: &mut ShellLine,
) -> Option<Step> {
    let next = at(chars, k + 1);
    match at(chars, k)? {
        '\\' => Some(Step::Blank(2)),
        '$' if next == Some('\'') => {
            *state = Lex::Ansi;
            Some(Step::Blank(2))
        }
        '(' if next == Some('(') => {
            shell.arithmetic += 1;
            Some(Step::Blank(2))
        }
        ')' if next == Some(')') && shell.arithmetic > 0 => {
            shell.arithmetic -= 1;
            Some(Step::Blank(2))
        }
        '<' if next == Some('<') && shell.arithmetic == 0 => {
            let opened = here_document(chars, k + 2).map(|(document, len)| {
                shell.documents.push(document);
                len
            });
            Some(Step::Blank(2 + opened.unwrap_or(0)))
        }
        _ => None,
    }
}

/// The here-document whose `<<` ends just before `j`, and the characters its
/// `-` and delimiter word span from `j`; `None` for a here-string's `<<<` or
/// an operator with no word.
fn here_document(chars: &[(usize, char)], j: usize) -> Option<(HereDoc, usize)> {
    if at(chars, j) == Some('<') {
        return None;
    }
    let strip_tabs = at(chars, j) == Some('-');
    let mut k = j + usize::from(strip_tabs);
    while at(chars, k).is_some_and(|c| c == ' ' || c == '\t') {
        k += 1;
    }
    let word =
        |from: usize, to: usize| -> String { chars[from..to].iter().map(|&(_, c)| c).collect() };
    let (delimiter, end) = match at(chars, k)? {
        quote @ ('\'' | '"') => {
            let close = (k + 1..chars.len()).find(|&i| at(chars, i) == Some(quote))?;
            (word(k + 1, close), close + 1)
        }
        first => {
            let start = k + usize::from(first == '\\');
            let end = (start..chars.len())
                .find(|&i| at(chars, i).is_some_and(|c| c.is_whitespace() || ";&|()<>".contains(c)))
                .unwrap_or(chars.len());
            (word(start, end), end)
        }
    };
    (!delimiter.is_empty()).then(|| {
        (
            HereDoc {
                delimiter,
                strip_tabs,
            },
            end - j,
        )
    })
}

/// Whether a quote at `k` starts a YAML scalar: as the line's first character
/// past its indent, after a flow collection's `[`, `{` or `,`, or after a
/// blank following a `-`, `:` or `?` indicator.
fn yaml_scalar_starts(chars: &[(usize, char)], k: usize) -> bool {
    let before = chars.get(..k).unwrap_or_default();
    let blank_before = before.last().is_none_or(|&(_, c)| c.is_whitespace());
    match before
        .iter()
        .rev()
        .map(|&(_, c)| c)
        .find(|c| !c.is_whitespace())
    {
        None | Some('[' | '{' | ',') => true,
        Some('-' | ':' | '?') => blank_before,
        Some(_) => false,
    }
}

/// The character at `k`.
fn at(chars: &[(usize, char)], k: usize) -> Option<char> {
    chars.get(k).map(|&(_, c)| c)
}

/// How many `c` run from `k`.
fn run(chars: &[(usize, char)], k: usize, c: char) -> usize {
    chars
        .get(k..)
        .map_or(0, |rest| rest.iter().take_while(|&&(_, d)| d == c).count())
}

/// The characters the character literal opening at `k` spans, or `None` where
/// the quote opens a lifetime or a label instead.
fn char_literal(chars: &[(usize, char)], k: usize) -> Option<usize> {
    let body = match at(chars, k + 1)? {
        '\\' => match at(chars, k + 2)? {
            'u' if at(chars, k + 3) == Some('{') => {
                (k + 4..k + 11).find(|&j| at(chars, j) == Some('}'))? - k
            }
            'x' => 4,
            _ => 2,
        },
        _ => 1,
    };
    (at(chars, k + 1 + body) == Some('\'')).then_some(body + 2)
}

#[cfg(test)]
mod tests {
    use super::{lex, Lex, Syntax};

    fn code_of(lines: &str) -> Vec<String> {
        code_in(Syntax::Rust, lines)
    }

    fn code_in(syntax: Syntax, lines: &str) -> Vec<String> {
        let mut state = Lex::default();
        lines
            .lines()
            .map(|line| lex(line, &mut state, syntax).code.trim_end().to_string())
            .collect()
    }

    /// Each line's comment, as `lines` lex in `syntax`.
    fn comments_in(syntax: Syntax, lines: &str) -> Vec<Option<String>> {
        let mut state = Lex::default();
        lines
            .lines()
            .map(|line| lex(line, &mut state, syntax).comment.map(str::to_string))
            .collect()
    }

    /// `before`, `n` blanks, then `after`.
    fn spaced(before: &str, n: usize, after: &str) -> String {
        format!("{before}{}{after}", " ".repeat(n))
    }

    #[test]
    fn literals_and_comments_are_blanked_and_code_kept_in_place() {
        assert_eq!(
            code_of("let s = \"a * 2\"; x"),
            [spaced("let s =", 8, "; x")]
        );
        assert_eq!(
            code_of("let s = r#\"a\"b\"#; x"),
            [spaced("let s =", 9, "; x")]
        );
        assert_eq!(code_of("f(/* 2 */ x) // y"), [spaced("f(", 8, "x)")]);
        assert_eq!(
            code_of("let c = '\\u{1e9}'; x"),
            [spaced("let c =", 10, "; x")]
        );
        assert_eq!(
            code_of("let c = '\\x41'; let d = '\\''; x"),
            [spaced(&spaced("let c =", 7, "; let d ="), 5, "; x")]
        );
    }

    #[test]
    fn a_lifetime_or_a_label_stays_code() {
        assert_eq!(code_of("fn f<'a>(x: &'a u8) {"), ["fn f<'a>(x: &'a u8) {"]);
        assert_eq!(code_of("'outer: loop {"), ["'outer: loop {"]);
    }

    #[test]
    fn a_block_comment_and_a_raw_string_carry_across_lines() {
        assert_eq!(code_of("a /*\n2 * x\n*/ b"), ["a", "", "   b"]);
        assert_eq!(
            code_of("let s = r\"\n2 * x\n\"; b"),
            ["let s =", "", " ; b"]
        );
    }

    #[test]
    fn a_rust_string_carries_its_raw_newlines() {
        let lines = "let s = \"a\n// in the string /* too\n\"; // after";
        assert_eq!(code_in(Syntax::Rust, lines), ["let s =", "", " ;"]);
        assert_eq!(
            comments_in(Syntax::Rust, lines),
            [None, None, Some("// after".to_string())]
        );
    }

    #[test]
    fn an_assembler_block_comment_ends_at_its_first_close() {
        assert_eq!(
            code_in(Syntax::Asm, "/* a /* b */ x"),
            [spaced("", 13, "x")]
        );
        assert_eq!(code_of("/* a /* b */ x */ y"), [spaced("", 18, "y")]);
    }

    #[test]
    fn an_apostrophe_inside_a_word_opens_no_string() {
        assert_eq!(
            comments_in(Syntax::Yaml, "name: Don't run # note"),
            [Some("# note".to_string())]
        );
        assert_eq!(
            comments_in(Syntax::Yaml, "x: 'a # b' # c"),
            [Some("# c".to_string())]
        );
    }

    #[test]
    fn a_shell_or_yaml_single_quoted_string_carries_its_newlines() {
        assert_eq!(
            comments_in(Syntax::Shell, "echo 'a\n'; # c"),
            [None, Some("# c".to_string())]
        );
        assert_eq!(
            comments_in(Syntax::Yaml, "k: 'a\n  b' # c"),
            [None, Some("# c".to_string())]
        );
        assert_eq!(comments_in(Syntax::Toml, "x = 'a\n'# c"), [None, None]);
    }

    #[test]
    fn a_shell_quote_opens_after_a_letter_and_not_once_escaped() {
        for (line, want) in [
            ("echo don\\'t # a", "# a"),
            ("x=a'b ' # b", "# b"),
            ("sed s'/a/b/' # c", "# c"),
            ("printf $'it\\'s' # d", "# d"),
            ("echo '''' # e", "# e"),
        ] {
            assert_eq!(
                comments_in(Syntax::Shell, line),
                [Some(want.to_string())],
                "{line}"
            );
        }
    }

    #[test]
    fn a_here_document_body_is_data_to_its_delimiter() {
        assert_eq!(
            comments_in(Syntax::Shell, "cat <<EOF # c\nDon't # body\nEOF\n# after"),
            [
                Some("# c".to_string()),
                None,
                None,
                Some("# after".to_string())
            ]
        );
        assert_eq!(
            comments_in(Syntax::Shell, "cat <<-'END'\n\tit's\n\tEND\n# after"),
            [None, None, None, Some("# after".to_string())]
        );
        assert_eq!(
            comments_in(Syntax::Shell, "cat <<< 'x' # c\n# next"),
            [Some("# c".to_string()), Some("# next".to_string())]
        );
        assert_eq!(
            comments_in(Syntax::Shell, "echo $((1<<2)) # c\n# next"),
            [Some("# c".to_string()), Some("# next".to_string())]
        );
    }

    #[test]
    fn a_yaml_quote_opens_only_where_a_scalar_starts() {
        for (line, want) in [
            ("name: rock 'n roll # a", "# a"),
            ("k: 'it''s' # b", "# b"),
            ("k: '''' # c", "# c"),
            ("- \"x\" # d", "# d"),
            ("k: [a, 'b'] # e", "# e"),
            ("size: 5\" pipe # f", "# f"),
        ] {
            assert_eq!(
                comments_in(Syntax::Yaml, line),
                [Some(want.to_string())],
                "{line}"
            );
        }
    }

    #[test]
    fn a_shell_comment_opens_after_an_operator_and_a_yaml_one_after_a_blank() {
        assert_eq!(
            comments_in(Syntax::Shell, "true;# a"),
            [Some("# a".to_string())]
        );
        assert_eq!(
            comments_in(Syntax::Shell, "a|# b"),
            [Some("# b".to_string())]
        );
        assert_eq!(comments_in(Syntax::Yaml, "k: a;#b"), [None]);
        assert_eq!(
            comments_in(Syntax::Yaml, "k: a #b"),
            [Some("#b".to_string())]
        );
    }

    #[test]
    fn an_assembler_comment_follows_its_targets_spelling() {
        assert_eq!(
            comments_in(Syntax::Asm, "nop #note"),
            [Some("#note".to_string())]
        );
        assert_eq!(
            code_in(Syntax::Aarch64Asm, "mov x0, #1 // c"),
            ["mov x0, #1"]
        );
        assert_eq!(comments_in(Syntax::Aarch64Asm, "mov x0, # 1"), [None]);
    }

    #[test]
    fn a_block_comment_is_kept_line_by_line() {
        let mut state = Lex::default();
        let first = lex("a /* b */ c /* d", &mut state, Syntax::Rust);
        assert_eq!(first.blocks, ["/* b */", "/* d"]);
        let second = lex("e */ f // g", &mut state, Syntax::Rust);
        assert_eq!(second.blocks, ["e */"]);
        assert_eq!(second.comment, Some("// g"));
    }

    #[test]
    fn a_toml_basic_triple_string_takes_escapes() {
        let line = "s = \"\"\"x \\\"\"\" y\"\"\" # c";
        assert_eq!(comments_in(Syntax::Toml, line), [Some("# c".to_string())]);
    }

    #[test]
    fn a_line_comment_ends_the_code_and_is_answered() {
        let mut state = Lex::default();
        let lexed = lex("x = 1; // why", &mut state, Syntax::Rust);
        assert_eq!(lexed.code, "x = 1; ");
        assert_eq!(lexed.comment, Some("// why"));
    }
}
