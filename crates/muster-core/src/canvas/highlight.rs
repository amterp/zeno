//! Colors for a Markdown canvas's fenced code, worked out here so the page needs no script.
//!
//! A canvas page may have its scripts turned off and never reaches the network, so a highlighter
//! that runs in the page is out. This one marks tokens with classes the page's stylesheet colors.
//! It is a lexer, not a parser: keywords, strings, comments, numbers and a few kinds of name, by
//! their spelling alone. A token it cannot place is copied out as plain text, so a mistake costs
//! a color and never a character.

/// The code as HTML with its tokens in classed spans, or nothing for a language not known here,
/// whose block is then written as plain text.
pub(super) fn highlight(language: &str, code: &str) -> Option<String> {
    let language = language.to_ascii_lowercase();
    if matches!(language.as_str(), "diff" | "patch") {
        return Some(diff(code));
    }
    let spec = spec(&language)?;
    let mut out = Output::default();
    Lexer { spec, code, at: 0, out: &mut out }.run();
    Some(out.html)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Keyword,
    String,
    Comment,
    Number,
    Constant,
    Property,
    Variable,
    Add,
    Delete,
    Hunk,
    Meta,
}

impl Class {
    fn name(self) -> &'static str {
        match self {
            Class::Keyword => "hl-keyword",
            Class::String => "hl-string",
            Class::Comment => "hl-comment",
            Class::Number => "hl-number",
            Class::Constant => "hl-constant",
            Class::Property => "hl-property",
            Class::Variable => "hl-variable",
            Class::Add => "hl-add",
            Class::Delete => "hl-delete",
            Class::Hunk => "hl-hunk",
            Class::Meta => "hl-meta",
        }
    }
}

#[derive(Default)]
struct Output {
    html: String,
}

impl Output {
    fn plain(&mut self, text: &str) {
        escape(&mut self.html, text);
    }

    fn span(&mut self, class: Class, text: &str) {
        if text.is_empty() {
            return;
        }
        self.html.push_str("<span class=\"");
        self.html.push_str(class.name());
        self.html.push_str("\">");
        escape(&mut self.html, text);
        self.html.push_str("</span>");
    }
}

/// What pulldown-cmark escapes in a code block's text, so a block keeps the bytes it would have
/// had without highlighting.
fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

/// A unified diff, colored by each line's first character.
///
/// A line's span stops before its newline, so the stylesheet can stretch it across the block
/// without a newline inside a box adding an empty line. Inside a hunk, `+++` and `---` are an
/// added and a removed line like any other; a hunk ends once it has held the lines its `@@`
/// header counts, and the next file's `---` and `+++` are headers again.
fn diff(code: &str) -> String {
    let mut out = Output::default();
    let mut hunk: Option<Hunk> = None;
    for line in code.split_inclusive('\n') {
        let (text, newline) = match line.strip_suffix('\n') {
            Some(text) => (text, "\n"),
            None => (line, ""),
        };
        if text.starts_with("diff ") || hunk.as_ref().is_some_and(Hunk::is_over) {
            hunk = None;
        }
        let class = if text.starts_with("@@") {
            hunk = Some(Hunk::from_header(text));
            Some(Class::Hunk)
        } else if text.starts_with('\\') {
            Some(Class::Meta)
        } else if let Some(hunk) = &mut hunk {
            hunk.take(text)
        } else if [
            "diff ",
            "index ",
            "--- ",
            "+++ ",
            "new file",
            "deleted file",
            "similarity",
            "rename ",
        ]
        .iter()
        .any(|header| text.starts_with(header))
        {
            Some(Class::Meta)
        } else if text.starts_with('+') {
            Some(Class::Add)
        } else if text.starts_with('-') {
            Some(Class::Delete)
        } else {
            None
        };
        match class {
            Some(class) => out.span(class, text),
            None => out.plain(text),
        }
        out.plain(newline);
    }
    out.html
}

/// The lines a hunk has still to hold, from its `@@ -a,b +c,d @@` header. Unknown for a header
/// that does not count its lines, whose hunk then lasts until the next `@@` or `diff`.
struct Hunk {
    left: Option<(u32, u32)>,
}

impl Hunk {
    fn from_header(header: &str) -> Hunk {
        let count = |range: &str| -> Option<u32> {
            match range.split_once(',') {
                Some((_, lines)) => lines.parse().ok(),
                None => range.parse::<u32>().ok().map(|_| 1),
            }
        };
        let mut ranges = header.trim_start_matches('@').split_whitespace();
        let old = ranges.next().and_then(|range| range.strip_prefix('-')).and_then(count);
        let new = ranges.next().and_then(|range| range.strip_prefix('+')).and_then(count);
        Hunk { left: old.zip(new) }
    }

    fn is_over(&self) -> bool {
        self.left == Some((0, 0))
    }

    /// The class of one line of this hunk, counted against what it has left.
    fn take(&mut self, line: &str) -> Option<Class> {
        let (class, old, new) = match line.chars().next() {
            Some('+') => (Some(Class::Add), 0, 1),
            Some('-') => (Some(Class::Delete), 1, 0),
            _ => (None, 1, 1),
        };
        if let Some((old_left, new_left)) = &mut self.left {
            *old_left = old_left.saturating_sub(old);
            *new_left = new_left.saturating_sub(new);
        }
        class
    }
}

/// How one language is spelled, as far as this lexer looks.
struct Spec {
    keywords: &'static [&'static str],
    constants: &'static [&'static str],
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    /// Quotes whose strings have no escapes, so a backslash in one is only a backslash: Go's
    /// backticks and a shell's single quotes.
    raw_quotes: &'static [char],
    /// `"""` and, where `'` is a quote, `'''` open a string that may span lines.
    triple_quotes: bool,
    /// `'` starts a string only when it closes within a few characters, as a Rust char does, so
    /// a lifetime such as `'a` stays plain.
    char_literals: bool,
    case: Case,
    /// `$name`, `${...}` and `$1` are variables, and `#` starts a comment only after a space.
    shell: bool,
    keys: Keys,
}

/// Whether a keyword matches only as written, or in any case as SQL's do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Sensitive,
    Insensitive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keys {
    None,
    /// A string followed by `:` is a key.
    Json,
    /// A name before `=` at the start of a line is a key, and a `[table]` line is a header.
    Toml,
}

const NO_SPEC: Spec = Spec {
    keywords: &[],
    constants: &[],
    line_comments: &[],
    block_comment: None,
    quotes: &['"'],
    raw_quotes: &[],
    triple_quotes: false,
    char_literals: false,
    case: Case::Sensitive,
    shell: false,
    keys: Keys::None,
};

fn spec(language: &str) -> Option<&'static Spec> {
    Some(match language {
        "rust" | "rs" => &RUST,
        "swift" => &SWIFT,
        "python" | "py" => &PYTHON,
        "js" | "javascript" | "jsx" | "mjs" | "cjs" | "ts" | "typescript" | "tsx" => &JAVASCRIPT,
        "go" | "golang" => &GO,
        "json" | "jsonc" => &JSON,
        "toml" => &TOML,
        "sql" => &SQL,
        "bash" | "sh" | "shell" | "zsh" | "console" => &SHELL,
        _ => return None,
    })
}

static RUST: Spec = Spec {
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
        "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "type",
        "unsafe", "use", "where", "while",
    ],
    constants: &["true", "false", "None", "Some", "Ok", "Err"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"'],
    char_literals: true,
    ..NO_SPEC
};

static SWIFT: Spec = Spec {
    keywords: &[
        "actor",
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "continue",
        "default",
        "defer",
        "do",
        "else",
        "enum",
        "extension",
        "fileprivate",
        "for",
        "func",
        "guard",
        "if",
        "import",
        "in",
        "init",
        "inout",
        "internal",
        "is",
        "let",
        "mutating",
        "private",
        "protocol",
        "public",
        "repeat",
        "return",
        "self",
        "Self",
        "some",
        "static",
        "struct",
        "subscript",
        "super",
        "switch",
        "throw",
        "throws",
        "try",
        "typealias",
        "var",
        "where",
        "while",
    ],
    constants: &["true", "false", "nil"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    triple_quotes: true,
    ..NO_SPEC
};

static PYTHON: Spec = Spec {
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is",
        "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
        "with", "yield",
    ],
    constants: &["True", "False", "None"],
    line_comments: &["#"],
    quotes: &['"', '\''],
    triple_quotes: true,
    ..NO_SPEC
};

static JAVASCRIPT: Spec = Spec {
    keywords: &[
        "abstract",
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "implements",
        "import",
        "in",
        "instanceof",
        "interface",
        "let",
        "new",
        "of",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "type",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    constants: &["true", "false", "null", "undefined", "NaN", "Infinity"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"', '\'', '`'],
    ..NO_SPEC
};

static GO: Spec = Spec {
    keywords: &[
        "break",
        "case",
        "chan",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "fallthrough",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "map",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "type",
        "var",
    ],
    constants: &["true", "false", "nil", "iota"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"', '\'', '`'],
    raw_quotes: &['`'],
    ..NO_SPEC
};

static JSON: Spec = Spec {
    constants: &["true", "false", "null"],
    line_comments: &["//"],
    block_comment: Some(("/*", "*/")),
    keys: Keys::Json,
    ..NO_SPEC
};

static TOML: Spec = Spec {
    constants: &["true", "false", "inf", "nan"],
    line_comments: &["#"],
    quotes: &['"', '\''],
    triple_quotes: true,
    keys: Keys::Toml,
    ..NO_SPEC
};

static SQL: Spec = Spec {
    keywords: &[
        "add",
        "all",
        "alter",
        "and",
        "as",
        "asc",
        "begin",
        "between",
        "by",
        "case",
        "commit",
        "create",
        "cross",
        "default",
        "delete",
        "desc",
        "distinct",
        "drop",
        "else",
        "end",
        "exists",
        "foreign",
        "from",
        "full",
        "group",
        "having",
        "if",
        "in",
        "index",
        "inner",
        "insert",
        "into",
        "is",
        "join",
        "key",
        "left",
        "like",
        "limit",
        "not",
        "offset",
        "on",
        "or",
        "order",
        "outer",
        "primary",
        "references",
        "returning",
        "right",
        "rollback",
        "select",
        "set",
        "table",
        "then",
        "union",
        "unique",
        "update",
        "values",
        "view",
        "when",
        "where",
        "with",
    ],
    constants: &["true", "false", "null"],
    line_comments: &["--"],
    block_comment: Some(("/*", "*/")),
    quotes: &['\''],
    case: Case::Insensitive,
    ..NO_SPEC
};

static SHELL: Spec = Spec {
    keywords: &[
        "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if",
        "in", "local", "readonly", "return", "select", "then", "until", "while",
    ],
    constants: &["true", "false"],
    line_comments: &["#"],
    quotes: &['"', '\''],
    raw_quotes: &['\''],
    shell: true,
    ..NO_SPEC
};

struct Lexer<'a> {
    spec: &'static Spec,
    code: &'a str,
    /// A byte offset, always on a character boundary.
    at: usize,
    out: &'a mut Output,
}

impl Lexer<'_> {
    fn run(mut self) {
        let mut plain_from = 0;
        while let Some(c) = self.rest().chars().next() {
            let start = self.at;
            let Some(class) = self.token(c) else {
                // A token with no class, such as a word that is not a keyword, is consumed
                // whole, so `if_ready` is not read as `if` and then `_ready`.
                if self.at == start {
                    self.at += c.len_utf8();
                }
                continue;
            };
            let token = &self.code[start..self.at];
            self.out.plain(&self.code[plain_from..start]);
            self.out.span(class, token);
            plain_from = self.at;
        }
        self.out.plain(&self.code[plain_from..]);
    }

    fn rest(&self) -> &str {
        &self.code[self.at..]
    }

    fn previous(&self) -> Option<char> {
        self.code[..self.at].chars().next_back()
    }

    /// Whether only spaces and tabs stand between the start of this line and here.
    fn at_line_start(&self) -> bool {
        line_starts_before(&self.code[..self.at])
    }

    /// Consumes the token starting here and says what it is. A plain token is consumed with
    /// no class; anything that is not a token leaves `at` where it was.
    fn token(&mut self, c: char) -> Option<Class> {
        let spec = self.spec;
        if self.comment_starts_here() {
            let end = self.rest().find('\n').unwrap_or(self.rest().len());
            self.at += end;
            return Some(Class::Comment);
        }
        if let Some((open, close)) = spec.block_comment
            && self.rest().starts_with(open)
        {
            self.at += open.len();
            self.at += self.rest().find(close).map_or(self.rest().len(), |end| end + close.len());
            return Some(Class::Comment);
        }
        if spec.keys == Keys::Toml && c == '[' && self.at_line_start() {
            self.at += self.rest().find('\n').unwrap_or(self.rest().len());
            return Some(Class::Property);
        }
        if let Some(class) = self.string(c) {
            return Some(class);
        }
        if spec.shell && c == '$' {
            return self.variable();
        }
        if c.is_ascii_digit() && !self.previous().is_some_and(is_word) {
            self.number();
            return Some(Class::Number);
        }
        if c.is_alphabetic() || c == '_' {
            return self.word();
        }
        None
    }

    fn comment_starts_here(&self) -> bool {
        let marked = self.spec.line_comments.iter().any(|marker| self.rest().starts_with(marker));
        // In a shell `#` is a comment only where a word could start: `${#list}` and `a#b` are not.
        marked && !(self.spec.shell && self.previous().is_some_and(|c| !c.is_whitespace()))
    }

    fn string(&mut self, c: char) -> Option<Class> {
        let spec = self.spec;
        let quoted = spec.quotes.contains(&c) || (spec.char_literals && c == '\'');
        if !quoted {
            return None;
        }
        let start = self.at;
        if spec.char_literals && c == '\'' {
            // A char holds one character or one escape: 'a', '\n', '\'', '\u{1F600}'. Anything
            // else is a lifetime or a label, `'a` in `<'a, 'b>`, and stays plain.
            let inside = &self.rest()[1..];
            let length = if let Some(escaped) = inside.strip_prefix('\\') {
                let unicode = escaped.strip_prefix("u{").and_then(|digits| digits.find('}'));
                match unicode {
                    Some(close) => 1 + 2 + close + 1,
                    None => 1 + escaped.chars().next().map_or(0, char::len_utf8),
                }
            } else {
                inside.chars().next().filter(|&c| c != '\'' && c != '\n').map_or(0, char::len_utf8)
            };
            if length == 0 || !inside[length..].starts_with('\'') {
                return None;
            }
            self.at += 1 + length + 1;
            return Some(Class::String);
        }
        let triple: String = [c; 3].iter().collect();
        if spec.triple_quotes && self.rest().starts_with(&triple) {
            self.at += 3;
            self.at += self.rest().find(&triple).map_or(self.rest().len(), |end| end + 3);
        } else {
            self.at += c.len_utf8();
            let escapes = !spec.raw_quotes.contains(&c);
            let spans_lines = c == '`' || spec.shell;
            let mut chars = self.rest().char_indices();
            let mut end = self.rest().len();
            while let Some((at, next)) = chars.next() {
                if escapes && next == '\\' {
                    chars.next();
                } else if next == c {
                    end = at + c.len_utf8();
                    break;
                } else if next == '\n' && !spans_lines {
                    end = at;
                    break;
                }
            }
            self.at += end;
        }
        if spec.keys == Keys::Json && self.rest().trim_start_matches([' ', '\t']).starts_with(':') {
            return Some(Class::Property);
        }
        if spec.keys == Keys::Toml && self.toml_key_ends_here(start) {
            return Some(Class::Property);
        }
        Some(Class::String)
    }

    fn variable(&mut self) -> Option<Class> {
        let rest = &self.rest()[1..];
        let length = if let Some(braced) = rest.strip_prefix('{') {
            braced.find('}').map(|end| end + 2)?
        } else if rest.starts_with(|c: char| c.is_ascii_digit() || "@*#?$!-".contains(c)) {
            1
        } else {
            let name = rest.find(|c: char| !is_word(c)).unwrap_or(rest.len());
            if name == 0 {
                return None;
            }
            name
        };
        self.at += 1 + length;
        Some(Class::Variable)
    }

    fn number(&mut self) {
        let mut chars = self.rest().char_indices().peekable();
        let mut end = self.rest().len();
        while let Some((at, c)) = chars.next() {
            let decimal = c == '.' && chars.peek().is_some_and(|&(_, next)| next.is_ascii_digit());
            if !(is_word(c) || decimal) {
                end = at;
                break;
            }
        }
        self.at += end;
    }

    fn word(&mut self) -> Option<Class> {
        let start = self.at;
        // A TOML bare key may hold dashes: `max-retries = 3`.
        let dashes = self.spec.keys == Keys::Toml;
        let end = self
            .rest()
            .find(|c: char| !(is_word(c) || (dashes && c == '-')))
            .unwrap_or(self.rest().len());
        self.at += end;
        let word = &self.code[start..self.at];
        let spec = self.spec;
        let listed = |list: &[&str]| {
            list.iter().any(|known| {
                if spec.case == Case::Insensitive {
                    known.eq_ignore_ascii_case(word)
                } else {
                    *known == word
                }
            })
        };
        if spec.keys == Keys::Toml && self.toml_key_ends_here(start) {
            return Some(Class::Property);
        }
        if listed(spec.keywords) {
            return Some(Class::Keyword);
        }
        if listed(spec.constants) {
            return Some(Class::Constant);
        }
        None
    }

    /// Whether the name or quoted key that started at `start` is a TOML key: first on its line,
    /// and followed by `=` or by `.` and another part of a dotted key.
    fn toml_key_ends_here(&self, start: usize) -> bool {
        let after = self.rest().trim_start_matches([' ', '\t']);
        if !(after.starts_with('=') || after.starts_with('.')) {
            return false;
        }
        let before = &self.code[..start];
        line_starts_before(before) || before.trim_end_matches([' ', '\t']).ends_with('.')
    }
}

/// Whether `before` ends at the start of a line, give or take spaces and tabs.
///
/// Reads back over the spaces and tabs alone rather than to the line's start: a token is checked
/// on every line it is on, and a one-line TOML array or JSON document can be megabytes long.
fn line_starts_before(before: &str) -> bool {
    let trimmed = before.trim_end_matches([' ', '\t']);
    trimmed.is_empty() || trimmed.ends_with('\n')
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::highlight;

    fn span(class: &str, text: &str) -> String {
        format!("<span class=\"hl-{class}\">{text}</span>")
    }

    fn highlighted(language: &str, code: &str) -> String {
        highlight(language, code).unwrap_or_else(|| panic!("{language} is not highlighted"))
    }

    /// The text a reader sees: the output with its tags taken out and its escapes undone.
    fn text_of(html: &str) -> String {
        let mut text = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' if in_tag => in_tag = false,
                _ if !in_tag => text.push(c),
                _ => {}
            }
        }
        text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
    }

    #[test]
    fn a_diff_colors_each_line_by_its_first_character() {
        let code = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@ fn main\n same\n-old\n+new\n--- gone\n\\ No newline at end of file\n";
        let html = highlighted("diff", code);
        for expected in [
            span("meta", "diff --git a/x b/x"),
            span("meta", "--- a/x"),
            span("meta", "+++ b/x"),
            span("hunk", "@@ -1,3 +1,3 @@ fn main"),
            span("delete", "-old"),
            span("add", "+new"),
            // Inside a hunk a removed line that starts `--- ` is a removed line, not a header.
            span("delete", "--- gone"),
            span("meta", "\\ No newline at end of file"),
        ] {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
        assert!(html.contains("\n same\n"), "a context line stays plain: {html}");
        assert!(!html.contains("\n</span>"), "a line's span ends before its newline: {html}");
    }

    #[test]
    fn a_hunk_ends_with_its_counted_lines_so_the_next_files_headers_are_headers() {
        let code = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-old\n+new\n same\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-a\n+b\n";
        let html = highlighted("diff", code);
        for expected in [
            span("meta", "--- a/y"),
            span("meta", "+++ b/y"),
            span("hunk", "@@ -1 +1 @@"),
            span("delete", "-a"),
            span("add", "+b"),
        ] {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
    }

    /// A one-line document as long as a canvas allows is read in one pass. Each token once read
    /// back to the start of its line, which made a 640 KB TOML array take seconds; this test
    /// would take minutes if that came back, rather than failing on a timing that varies.
    #[test]
    fn a_line_a_megabyte_long_is_read_once() {
        let line = format!("values = [{}]", "\"x\", ".repeat(210_000));
        let html = highlighted("toml", &line);
        assert!(html.starts_with(&span("property", "values")), "{}", &html[..80]);
        assert_eq!(text_of(&html), line);
    }

    #[test]
    fn a_char_holds_one_character_or_one_escape() {
        let html = highlighted("rust", "fn f<'a, 'b>(x: &'a str) { ['\\'', '\\u{1F600}', 'é'] }");
        assert!(html.contains("&lt;'a, 'b&gt;"), "lifetimes stay plain: {html}");
        for expected in
            [span("string", "'\\''"), span("string", "'\\u{1F600}'"), span("string", "'é'")]
        {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
    }

    #[test]
    fn a_raw_string_ends_at_its_quote_even_after_a_backslash() {
        let html = highlighted("go", "p := `C:\\`\nfunc f() {}");
        assert!(html.contains(&span("string", "`C:\\`")), "{html}");
        assert!(html.contains(&span("keyword", "func")), "the code after it is code: {html}");
        let html = highlighted("bash", "echo 'a\\' if");
        assert!(html.contains(&span("string", "'a\\'")), "{html}");
    }

    #[test]
    fn rust_marks_keywords_strings_comments_and_numbers() {
        let html = highlighted(
            "rust",
            "fn main<'a>() { let x = \"<b>\"; // done\n    if_ready(0x1F, 'c', 1.5) }",
        );
        for expected in [
            span("keyword", "fn"),
            span("keyword", "let"),
            span("string", "\"&lt;b&gt;\""),
            span("comment", "// done"),
            span("number", "0x1F"),
            span("string", "'c'"),
            span("number", "1.5"),
        ] {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
        assert!(html.contains("&lt;'a&gt;"), "a lifetime stays plain: {html}");
        assert!(
            !html.contains(&span("keyword", "if")),
            "a word starting with a keyword is not one"
        );
    }

    #[test]
    fn each_language_marks_what_it_spells_its_own_way() {
        let cases = [
            (
                "swift",
                "guard let x = y else { return nil }",
                vec![span("keyword", "guard"), span("constant", "nil")],
            ),
            (
                "python",
                "def f():\n    \"\"\"doc\nmore\"\"\"\n    return None  # why",
                vec![
                    span("keyword", "def"),
                    span("string", "\"\"\"doc\nmore\"\"\""),
                    span("constant", "None"),
                    span("comment", "# why"),
                ],
            ),
            (
                "ts",
                "const s = `a\nb`; /* c */",
                vec![
                    span("keyword", "const"),
                    span("string", "`a\nb`"),
                    span("comment", "/* c */"),
                ],
            ),
            (
                "go",
                "func main() { var x = nil }",
                vec![span("keyword", "func"), span("constant", "nil")],
            ),
            (
                "json",
                "{\"key\": \"value\", \"n\": 2, \"ok\": true}",
                vec![
                    span("property", "\"key\""),
                    span("string", "\"value\""),
                    span("number", "2"),
                    span("constant", "true"),
                ],
            ),
            (
                "toml",
                "[server]\nmax-retries = 3\nname = 'x' # note",
                vec![
                    span("property", "[server]"),
                    span("property", "max-retries"),
                    span("number", "3"),
                    span("string", "'x'"),
                    span("comment", "# note"),
                ],
            ),
            (
                "sql",
                "SELECT name FROM users WHERE id = 1 -- one",
                vec![
                    span("keyword", "SELECT"),
                    span("keyword", "FROM"),
                    span("keyword", "WHERE"),
                    span("comment", "-- one"),
                ],
            ),
            (
                "bash",
                "if [ -n \"$HOME\" ]; then echo ${#list} $1 # end\nfi",
                vec![
                    span("keyword", "if"),
                    span("string", "\"$HOME\""),
                    span("variable", "${#list}"),
                    span("variable", "$1"),
                    span("comment", "# end"),
                    span("keyword", "fi"),
                ],
            ),
        ];
        for (language, code, expected) in cases {
            let html = highlighted(language, code);
            for expected in expected {
                assert!(html.contains(&expected), "{language}: missing {expected} in {html}");
            }
        }
    }

    #[test]
    fn a_language_not_known_here_is_not_highlighted() {
        assert_eq!(highlight("brainfuck", "+[>+<-]"), None);
        assert_eq!(highlight("", "plain"), None);
        assert!(highlight("Rust", "fn").is_some(), "a language's name is matched in any case");
    }

    /// Highlighting adds color and nothing else: whatever the lexer makes of a sample, including
    /// one it reads wrongly, the reader sees every character of it once.
    #[test]
    fn every_language_keeps_every_character() {
        let sample = "fn f(a: &str) -> i32 { /* c\n */ let s = \"q\\\"<>&\"; 'x' 'a # $v ${w} 1.2e3 [t]\nk = `u` -- d\n// e\n@@ +1 -2\n+add\n-del\n\"unterminated\n é 漢字 '";
        for language in
            ["rust", "swift", "python", "js", "go", "json", "toml", "sql", "bash", "diff"]
        {
            let html = highlighted(language, sample);
            assert_eq!(text_of(&html), sample, "{language} changed the text: {html}");
        }
    }
}
